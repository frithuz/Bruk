//! HTTP requests and verified downloads for modules, limited to the hosts each module asks for.
//!
//! Requests go through `ureq` with the operating system's certificate verifier. Redirects are
//! followed here rather than by `ureq`, so every hop's host is checked against the module's
//! [`factory_module_api::Capability::Network`] list, and credentials aren't carried to another host.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    sync::Arc,
    time::{Duration, Instant},
};

use base64::Engine as _;
use factory_module_api::{
    CancelToken, CapabilityRequest, ModuleId, ProgressReport, ProgressSink,
    services::{
        Checksum, DEFAULT_MAX_RESPONSE_BYTES, DownloadOutcome, DownloadRequest, HttpError,
        HttpMethod, HttpRequest, HttpResponse, HttpService,
    },
};
use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::{gate::Gate, storage::HostStorageService};

/// Redirects followed before a request fails.
pub const MAX_REDIRECTS: usize = 10;

/// Headers that carry credentials, which a redirect to another host drops: `x-api-key` is how
/// API keys go to It's a Plan, among others.
const CREDENTIAL_HEADERS: [&str; 3] = ["authorization", "cookie", "x-api-key"];

/// How long a [`HttpService::get`] or [`HttpService::send`] may take when the request doesn't say.
const DEFAULT_GET_TIMEOUT: Duration = Duration::from_secs(120);

/// How often a download reports progress at most.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

const CHUNK: usize = 64 * 1024;

/// A response whose body hasn't been read yet.
pub(crate) struct TransportResponse {
    pub(crate) status: u16,
    /// Header names in lowercase.
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) body: Box<dyn Read + Send>,
}

/// Sends one request without following redirects. The real one is [`UreqTransport`]; tests use
/// scripted ones.
pub(crate) trait HttpTransport: Send + Sync {
    fn send(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
        timeout: Option<Duration>,
    ) -> Result<TransportResponse, HttpError>;
}

/// [`HttpTransport`] over `ureq`, verifying certificates with the operating system.
pub(crate) struct UreqTransport {
    agent: ureq::Agent,
    user_agent: String,
}

impl UreqTransport {
    pub(crate) fn agent() -> ureq::Agent {
        ureq::Agent::config_builder()
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .build()
            .into()
    }

    pub(crate) fn new(app_version: &str) -> Self {
        Self {
            agent: Self::agent(),
            user_agent: format!("Bruk/{app_version}"),
        }
    }
}

impl UreqTransport {
    /// `request` with Bruk's `User-Agent` (unless the module set one), `headers` and `timeout`.
    fn prepare<B>(
        &self,
        mut request: ureq::RequestBuilder<B>,
        headers: &BTreeMap<String, String>,
        timeout: Option<Duration>,
    ) -> ureq::RequestBuilder<B> {
        if !headers
            .keys()
            .any(|name| name.eq_ignore_ascii_case("user-agent"))
        {
            request = request.header("User-Agent", &self.user_agent);
        }
        for (name, value) in headers {
            request = request.header(name, value);
        }
        match timeout {
            Some(timeout) => request.config().timeout_global(Some(timeout)).build(),
            None => request,
        }
    }
}

impl HttpTransport for UreqTransport {
    fn send(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
        timeout: Option<Duration>,
    ) -> Result<TransportResponse, HttpError> {
        let sent = match method {
            HttpMethod::Get => self.prepare(self.agent.get(url), headers, timeout).call(),
            HttpMethod::Delete => {
                let request = self.prepare(self.agent.delete(url), headers, timeout);
                match body {
                    Some(body) => request.force_send_body().send(body),
                    None => request.call(),
                }
            }
            HttpMethod::Post => self
                .prepare(self.agent.post(url), headers, timeout)
                .send(body.unwrap_or_default()),
            HttpMethod::Put => self
                .prepare(self.agent.put(url), headers, timeout)
                .send(body.unwrap_or_default()),
            HttpMethod::Patch => self
                .prepare(self.agent.patch(url), headers, timeout)
                .send(body.unwrap_or_default()),
            other => {
                return Err(HttpError::Denied {
                    reason: format!("Bruk can't send {other} requests"),
                });
            }
        };
        let response = sent.map_err(|err| match err {
            ureq::Error::Timeout(_) => HttpError::TimedOut {
                url: url.to_owned(),
            },
            other => HttpError::Network {
                url: url.to_owned(),
                message: other.to_string(),
            },
        })?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                Some((
                    name.as_str().to_ascii_lowercase(),
                    value.to_str().ok()?.to_owned(),
                ))
            })
            .collect();
        Ok(TransportResponse {
            status,
            headers,
            body: Box::new(response.into_body().into_reader()),
        })
    }
}

/// The lowercase host of an `https://` URL.
pub(crate) fn https_host(url: &str) -> Result<String, HttpError> {
    let invalid = |reason: &str| HttpError::InvalidUrl {
        url: url.to_owned(),
        reason: reason.to_owned(),
    };
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| invalid("it has no scheme"))?;
    if !scheme.eq_ignore_ascii_case("https") {
        return Err(invalid("modules can only fetch https:// URLs"));
    }
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let host_and_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host_and_port.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => host_and_port,
    };
    if host.is_empty() {
        return Err(invalid("it has no host"));
    }
    Ok(host.to_ascii_lowercase())
}

/// Where a redirect's `Location` points, relative to the URL that sent it.
fn resolve_redirect(base: &str, location: &str) -> String {
    if location.contains("://") {
        return location.to_owned();
    }
    let scheme_end = base.find("://").map_or(0, |end| end + 3);
    if let Some(rest) = location.strip_prefix("//") {
        return format!("{}{rest}", &base[..scheme_end]);
    }
    let authority_end = base[scheme_end..]
        .find(['/', '?', '#'])
        .map_or(base.len(), |offset| scheme_end + offset);
    if location.starts_with('/') {
        return format!("{}{location}", &base[..authority_end]);
    }
    let path_end = base
        .find(['?', '#'])
        .unwrap_or(base.len())
        .max(authority_end);
    match base[authority_end..path_end].rfind('/') {
        Some(slash) => format!("{}{location}", &base[..=authority_end + slash]),
        None => format!("{}/{location}", &base[..authority_end]),
    }
}

/// [`HttpService`] for one module.
pub(crate) struct HostHttpService {
    module_id: ModuleId,
    gate: Arc<Gate>,
    storage: Arc<HostStorageService>,
    transport: Arc<dyn HttpTransport>,
}

impl HostHttpService {
    pub(crate) fn new(
        module_id: ModuleId,
        gate: Arc<Gate>,
        storage: Arc<HostStorageService>,
        transport: Arc<dyn HttpTransport>,
    ) -> Self {
        Self {
            module_id,
            gate,
            storage,
            transport,
        }
    }

    fn check_host(&self, url: &str, record: &mut RequestLog) -> Result<String, HttpError> {
        let host = self
            .gate
            .http_host(url)
            .inspect_err(|_| record.host = "-".into())?;
        record.host = host.clone();
        self.gate
            .authorize(CapabilityRequest::Network { host: &host })
            .map_err(|reason| HttpError::Denied { reason })?;
        Ok(host)
    }

    /// Sends the request, following redirects whose hosts the module may reach: a 307 or 308
    /// repeats it, any other redirect turns it into a GET without the body.
    fn open(
        &self,
        record: &mut RequestLog,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
        timeout: Option<Duration>,
        cancel: &CancelToken,
    ) -> Result<(String, TransportResponse), HttpError> {
        let mut current = url.to_owned();
        let mut host = self.check_host(&current, record)?;
        let mut headers = headers.clone();
        let mut method = record.method;
        let mut body = body;
        for redirects in 0..=MAX_REDIRECTS {
            if cancel.is_cancelled() {
                return Err(HttpError::Cancelled);
            }
            let response = self
                .transport
                .send(method, &current, &headers, body, timeout)?;
            record.status = Some(response.status);
            let is_redirect = matches!(response.status, 301 | 302 | 303 | 307 | 308);
            if !is_redirect || self.gate.exporter() {
                return Ok((current, response));
            }
            if !matches!(response.status, 307 | 308) && method != HttpMethod::Get {
                method = HttpMethod::Get;
                body = None;
                headers.retain(|name, _| {
                    !name.eq_ignore_ascii_case("content-type")
                        && !name.eq_ignore_ascii_case("content-length")
                });
            }
            let location = response
                .headers
                .get("location")
                .ok_or_else(|| HttpError::Network {
                    url: current.clone(),
                    message: format!("HTTP {} redirect without a Location", response.status),
                })?;
            current = resolve_redirect(&current, location);
            record.redirects = redirects + 1;
            record.status = None;
            let next_host = self.check_host(&current, record)?;
            if next_host != host {
                // Credentials meant for one host don't follow a redirect to another.
                headers.retain(|name, _| {
                    !CREDENTIAL_HEADERS
                        .iter()
                        .any(|credential| name.eq_ignore_ascii_case(credential))
                });
                host = next_host;
            }
        }
        Err(HttpError::Network {
            url: url.to_owned(),
            message: format!("more than {MAX_REDIRECTS} redirects"),
        })
    }
}

fn io_error(err: io::Error) -> HttpError {
    HttpError::Io {
        message: err.to_string(),
    }
}

fn read_error(url: &str, err: io::Error) -> HttpError {
    if err.kind() == io::ErrorKind::TimedOut {
        HttpError::TimedOut {
            url: url.to_owned(),
        }
    } else {
        HttpError::Network {
            url: url.to_owned(),
            message: err.to_string(),
        }
    }
}

/// Reads `body` to the end, failing past `limit` bytes or when `cancel` fires.
fn read_limited(
    mut body: impl Read,
    limit: u64,
    url: &str,
    cancel: &CancelToken,
) -> Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    let mut chunk = vec![0; CHUNK];
    loop {
        if cancel.is_cancelled() {
            return Err(HttpError::Cancelled);
        }
        let read = match body.read(&mut chunk) {
            Ok(0) => return Ok(out),
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(read_error(url, err)),
        };
        if out.len() as u64 + read as u64 > limit {
            return Err(HttpError::TooLarge {
                url: url.to_owned(),
                limit,
            });
        }
        out.extend_from_slice(&chunk[..read]);
    }
}

/// The only request data sent to the log. Never format HttpError itself: it can contain
/// the original URL, a server message or the contents of a header.
struct RequestLog {
    method: HttpMethod,
    host: String,
    status: Option<u16>,
    redirects: usize,
    started: Instant,
}

impl RequestLog {
    fn new(method: HttpMethod, url: &str) -> Self {
        Self {
            method,
            host: https_host(url).unwrap_or_else(|_| "-".to_owned()),
            status: None,
            redirects: 0,
            started: Instant::now(),
        }
    }

    fn finish<T>(self, module: &ModuleId, result: Result<T, HttpError>) -> Result<T, HttpError> {
        let kind = match &result {
            Ok(_) if self.status.is_some_and(|code| !(200..300).contains(&code)) => "status",
            Ok(_) => "",
            Err(HttpError::Denied { .. }) => "denied",
            Err(HttpError::InvalidUrl { .. }) => "invalid_url",
            Err(HttpError::Status { .. }) => "status",
            Err(HttpError::TooLarge { .. }) => "too_large",
            Err(HttpError::ChecksumMismatch { .. }) => "checksum",
            Err(HttpError::SizeMismatch { .. }) => "size_mismatch",
            Err(HttpError::TimedOut { .. }) => "timeout",
            Err(HttpError::Cancelled) => "cancelled",
            Err(HttpError::Network { .. }) => "network",
            Err(HttpError::Decode { .. }) => "decode",
            Err(HttpError::Io { .. }) => "io",
            Err(_) => "other",
        };
        let ms = self.started.elapsed().as_millis();
        let status = self
            .status
            .map_or_else(|| "-".into(), |code| code.to_string());
        let method = self.method;
        let host = crate::permission_host(Some(&self.host));
        let redirects = self.redirects;
        if kind.is_empty() {
            log::info!(target: "bruk::modules",
                "http.request module={module} method={method} host={host} status={status} redirects={redirects} ms={ms}");
        } else {
            log::warn!(target: "bruk::modules",
                "http.request_failed module={module} method={method} host={host} error_kind={kind} status={status} redirects={redirects} ms={ms}");
        }
        result
    }
}

impl HttpService for HostHttpService {
    fn get(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        if request.method != HttpMethod::Get {
            return RequestLog::new(request.method, &request.url).finish(
                &self.module_id,
                Err(HttpError::Denied {
                    reason: format!(
                        "a {} request has to go through HttpService::send",
                        request.method
                    ),
                }),
            );
        }
        self.send(request, cancel)
    }

    fn send(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        let mut record = RequestLog::new(request.method, &request.url);
        let timeout = request
            .timeout_secs
            .map_or(DEFAULT_GET_TIMEOUT, Duration::from_secs);
        let result = self
            .open(
                &mut record,
                &request.url,
                &request.headers,
                request.body.as_deref(),
                Some(timeout),
                cancel,
            )
            .and_then(|(final_url, response)| {
                let limit = request.max_bytes.unwrap_or(DEFAULT_MAX_RESPONSE_BYTES);
                let body = read_limited(response.body, limit, &final_url, cancel)?;
                let mut out = HttpResponse::new(response.status, final_url, body);
                for (name, value) in response.headers {
                    out = out.with_header(name, value);
                }
                Ok(out)
            });
        record.finish(&self.module_id, result)
    }

    fn download_file(
        &self,
        request: DownloadRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<DownloadOutcome, HttpError> {
        let mut record = RequestLog::new(HttpMethod::Get, &request.url);
        let result = self.download(&mut record, request, progress, cancel);
        record.finish(&self.module_id, result)
    }
}

impl HostHttpService {
    fn download(
        &self,
        record: &mut RequestLog,
        request: DownloadRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<DownloadOutcome, HttpError> {
        let destination = self
            .storage
            .resolve_writable(&request.destination)
            .map_err(|err| HttpError::Denied {
                reason: err.to_string(),
            })?;
        let mut verifier = match &request.checksum {
            Some(checksum) => Some(Verifier::new(checksum)?),
            None => None,
        };
        let parent = destination.parent().expect("a file inside module storage");
        fs::create_dir_all(parent).map_err(io_error)?;
        let (final_url, response) = self.open(
            record,
            &request.url,
            &request.headers,
            None,
            request.timeout_secs.map(Duration::from_secs),
            cancel,
        )?;
        if !(200..300).contains(&response.status) {
            return Err(HttpError::Status {
                url: final_url,
                status: response.status,
            });
        }
        let total = request.expected_size.or_else(|| {
            response
                .headers
                .get("content-length")
                .and_then(|length| length.trim().parse().ok())
        });
        if let (Some(limit), Some(total)) = (request.max_bytes, total)
            && total > limit
        {
            return Err(HttpError::TooLarge {
                url: final_url,
                limit,
            });
        }

        // Never follow a pre-existing .part symlink or share a partial file
        // with another download. Dropping the tempfile cleans up any failure.
        let mut part = tempfile::Builder::new()
            .suffix(".part")
            .tempfile_in(parent)
            .map_err(io_error)?;
        let phase = format!(
            "Downloading {}",
            destination.file_name().map_or_else(
                || final_url.clone(),
                |name| name.to_string_lossy().into_owned()
            )
        );
        let bytes = stream_to_file(
            response.body,
            part.as_file_mut(),
            &final_url,
            request.max_bytes,
            verifier.as_mut(),
            &mut |bytes| progress.report(ProgressReport::bytes(&phase, bytes, total)),
            cancel,
        )?;
        if let Some(expected) = request.expected_size
            && expected != bytes
        {
            return Err(HttpError::SizeMismatch {
                url: final_url,
                expected,
                actual: bytes,
            });
        }
        if let Some(verifier) = verifier {
            verifier.verify(&final_url)?;
        }
        // The final progress acknowledgement may itself have cancelled the call.
        if cancel.is_cancelled() {
            return Err(HttpError::Cancelled);
        }
        part.persist(&destination)
            .map_err(|err| io_error(err.error))?;
        Ok(DownloadOutcome::new(destination, bytes))
    }
}

/// Streams `body` into `file`, hashing and counting it, and reporting progress at most every
/// [`PROGRESS_INTERVAL`]. Returns the byte count.
fn stream_to_file(
    mut body: Box<dyn Read + Send>,
    file: &mut File,
    url: &str,
    max_bytes: Option<u64>,
    mut verifier: Option<&mut Verifier>,
    report: &mut dyn FnMut(u64),
    cancel: &CancelToken,
) -> Result<u64, HttpError> {
    let mut chunk = vec![0; CHUNK];
    let mut bytes = 0_u64;
    let mut last_report: Option<Instant> = None;
    report(0);
    loop {
        if cancel.is_cancelled() {
            return Err(HttpError::Cancelled);
        }
        let read = match body.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(read_error(url, err)),
        };
        bytes += read as u64;
        if let Some(limit) = max_bytes
            && bytes > limit
        {
            return Err(HttpError::TooLarge {
                url: url.to_owned(),
                limit,
            });
        }
        if let Some(verifier) = verifier.as_deref_mut() {
            verifier.update(&chunk[..read]);
        }
        file.write_all(&chunk[..read]).map_err(io_error)?;
        if last_report.is_none_or(|at| at.elapsed() >= PROGRESS_INTERVAL) {
            report(bytes);
            last_report = Some(Instant::now());
        }
    }
    file.sync_all().map_err(io_error)?;
    report(bytes);
    Ok(bytes)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Algorithm {
    Sha256,
    Sha384,
    Sha512,
}

impl Algorithm {
    fn sri_name(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
        }
    }
}

/// Hashes a download as it streams, and checks it against its [`Checksum`].
struct Verifier {
    expected: Expected,
    sha256: Option<Sha256>,
    sha384: Option<Sha384>,
    sha512: Option<Sha512>,
}

enum Expected {
    Sha256Hex(String),
    /// SRI hashes of the strongest algorithm the string lists, as written and decoded.
    Sri {
        written: String,
        algorithm: Algorithm,
        digests: Vec<Vec<u8>>,
    },
}

impl Verifier {
    fn new(checksum: &Checksum) -> Result<Self, HttpError> {
        let expected = match checksum {
            Checksum::Sha256Hex(hex) => Expected::Sha256Hex(hex.trim().to_ascii_lowercase()),
            Checksum::Sri(sri) => {
                let parsed: Vec<(Algorithm, Vec<u8>)> = sri
                    .split_whitespace()
                    .filter_map(|token| {
                        let token = token.split('?').next()?;
                        let (name, digest) = token.split_once('-')?;
                        let algorithm = match name.to_ascii_lowercase().as_str() {
                            "sha256" => Algorithm::Sha256,
                            "sha384" => Algorithm::Sha384,
                            "sha512" => Algorithm::Sha512,
                            _ => return None,
                        };
                        let digest = base64::engine::general_purpose::STANDARD
                            .decode(digest)
                            .or_else(|_| {
                                base64::engine::general_purpose::STANDARD_NO_PAD.decode(digest)
                            })
                            .ok()?;
                        Some((algorithm, digest))
                    })
                    .collect();
                let Some(algorithm) = parsed.iter().map(|(algorithm, _)| *algorithm).max() else {
                    return Err(HttpError::InvalidUrl {
                        url: sri.clone(),
                        reason: "the integrity string has no SHA-256, SHA-384 or SHA-512 hash"
                            .to_owned(),
                    });
                };
                Expected::Sri {
                    written: sri.clone(),
                    algorithm,
                    digests: parsed
                        .into_iter()
                        .filter(|(a, _)| *a == algorithm)
                        .map(|(_, digest)| digest)
                        .collect(),
                }
            }
            other => {
                return Err(HttpError::InvalidUrl {
                    url: other.to_string(),
                    reason: "this Bruk can't check that kind of checksum".to_owned(),
                });
            }
        };
        let algorithm = match &expected {
            Expected::Sha256Hex(_) => Algorithm::Sha256,
            Expected::Sri { algorithm, .. } => *algorithm,
        };
        Ok(Self {
            expected,
            sha256: (algorithm == Algorithm::Sha256).then(Sha256::new),
            sha384: (algorithm == Algorithm::Sha384).then(Sha384::new),
            sha512: (algorithm == Algorithm::Sha512).then(Sha512::new),
        })
    }

    fn update(&mut self, bytes: &[u8]) {
        if let Some(hasher) = &mut self.sha256 {
            hasher.update(bytes);
        }
        if let Some(hasher) = &mut self.sha384 {
            hasher.update(bytes);
        }
        if let Some(hasher) = &mut self.sha512 {
            hasher.update(bytes);
        }
    }

    fn verify(self, url: &str) -> Result<(), HttpError> {
        let digest: Vec<u8> = if let Some(hasher) = self.sha256 {
            hasher.finalize().to_vec()
        } else if let Some(hasher) = self.sha384 {
            hasher.finalize().to_vec()
        } else if let Some(hasher) = self.sha512 {
            hasher.finalize().to_vec()
        } else {
            Vec::new()
        };
        let (matches, expected, actual) = match self.expected {
            Expected::Sha256Hex(hex) => {
                let actual: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                (actual == hex, hex, actual)
            }
            Expected::Sri {
                written,
                algorithm,
                digests,
            } => (
                digests.contains(&digest),
                written,
                format!(
                    "{}-{}",
                    algorithm.sri_name(),
                    base64::engine::general_purpose::STANDARD.encode(&digest)
                ),
            ),
        };
        if matches {
            Ok(())
        } else {
            Err(HttpError::ChecksumMismatch {
                url: url.to_owned(),
                expected,
                actual,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use factory_module_api::{NoProgress, services::StorageService};

    use super::*;

    #[derive(Clone)]
    struct Reply {
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
    }

    /// Answers from fixtures by URL and records what was sent.
    #[derive(Default)]
    struct ScriptedTransport {
        replies: Mutex<BTreeMap<String, Reply>>,
        sent: Mutex<Vec<(String, BTreeMap<String, String>)>>,
        /// The method and body of each request, in the order sent.
        bodies: Mutex<Vec<(HttpMethod, Option<Vec<u8>>)>>,
    }

    impl ScriptedTransport {
        fn reply(&self, url: &str, status: u16, body: &[u8]) {
            self.replies.lock().unwrap().insert(
                url.to_owned(),
                Reply {
                    status,
                    headers: Vec::new(),
                    body: body.to_vec(),
                },
            );
        }

        fn redirect(&self, from: &str, to: &str) {
            self.replies.lock().unwrap().insert(
                from.to_owned(),
                Reply {
                    status: 302,
                    headers: vec![("location", to.to_owned())],
                    body: Vec::new(),
                },
            );
        }

        fn redirect_with(&self, from: &str, to: &str, status: u16) {
            self.replies.lock().unwrap().insert(
                from.to_owned(),
                Reply {
                    status,
                    headers: vec![("location", to.to_owned())],
                    body: Vec::new(),
                },
            );
        }

        fn sent(&self) -> Vec<(String, BTreeMap<String, String>)> {
            self.sent.lock().unwrap().clone()
        }

        fn bodies(&self) -> Vec<(HttpMethod, Option<Vec<u8>>)> {
            self.bodies.lock().unwrap().clone()
        }
    }

    impl HttpTransport for ScriptedTransport {
        fn send(
            &self,
            method: HttpMethod,
            url: &str,
            headers: &BTreeMap<String, String>,
            body: Option<&[u8]>,
            _timeout: Option<Duration>,
        ) -> Result<TransportResponse, HttpError> {
            self.sent
                .lock()
                .unwrap()
                .push((url.to_owned(), headers.clone()));
            self.bodies
                .lock()
                .unwrap()
                .push((method, body.map(<[u8]>::to_vec)));
            let reply = self
                .replies
                .lock()
                .unwrap()
                .get(url)
                .cloned()
                .unwrap_or(Reply {
                    status: 404,
                    headers: Vec::new(),
                    body: Vec::new(),
                });
            Ok(TransportResponse {
                status: reply.status,
                headers: reply
                    .headers
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v))
                    .collect(),
                body: Box::new(io::Cursor::new(reply.body)),
            })
        }
    }

    struct Fixture {
        _home: tempfile::TempDir,
        storage: Arc<HostStorageService>,
        transport: Arc<ScriptedTransport>,
        service: HostHttpService,
    }

    fn fixture(hosts: &[&str]) -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let module = ModuleId::from_static("bruk.codex");
        let storage = Arc::new(HostStorageService::new(
            &home.path().join("modules"),
            &module,
        ));
        let transport = Arc::new(ScriptedTransport::default());
        use factory_module_api::{Capability, ModuleManifest};
        let manifest = ModuleManifest::new(module.clone(), "Test", "1.0")
            .with_capability(Capability::network(hosts.iter().copied()))
            .with_capability(Capability::Storage);
        let service = HostHttpService::new(
            module,
            Gate::new(&manifest, None),
            storage.clone(),
            transport.clone(),
        );
        Fixture {
            _home: home,
            storage,
            transport,
            service,
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    #[test]
    fn requests_log_exactly_one_safe_outcome_after_reading_the_body() {
        let f = fixture(&["cdn.example", "objects.example"]);
        let url = "https://who:credential@cdn.example/private-path?query-secret";
        let next = "https://objects.example/download?redirect-secret";
        f.transport.redirect(url, next);
        f.transport.reply(next, 200, b"response-secret");
        let request = HttpRequest::post(url)
            .with_header("Authorization", "header-secret")
            .with_body("body-secret");
        let cancel = CancelToken::new();
        let logged = crate::log::capture("bruk::modules", || {
            f.service.send(request.clone(), &cancel).unwrap();
            assert!(f.service.send(request.with_max_bytes(2), &cancel).is_err());
            f.transport.reply(next, 401, b"auth-secret");
            assert_eq!(
                f.service
                    .get(HttpRequest::get(next), &cancel)
                    .unwrap()
                    .status,
                401
            );
            f.transport.redirect(url, "https://denied.example/secret");
            assert!(f.service.get(HttpRequest::get(url), &cancel).is_err());
        });
        assert_eq!(logged.lines().count(), 4, "{logged}");
        assert!(logged.contains("method=POST host=objects.example status=200 redirects=1 ms="));
        assert!(logged.contains("error_kind=too_large status=200 redirects=1"));
        assert!(logged.contains("error_kind=status status=401"));
        assert!(logged.contains("host=denied.example error_kind=denied status=- redirects=1"));
        for hidden in [
            "credential",
            "Authorization",
            "private-path",
            "secret",
            "https://",
        ] {
            assert!(!logged.contains(hidden), "{logged}");
        }
    }

    #[test]
    fn gets_follow_redirects_only_to_allowed_hosts() {
        let f = fixture(&["cdn.example", "objects.example"]);
        f.transport.redirect(
            "https://cdn.example/registry.json",
            "https://objects.example/r.json",
        );
        f.transport
            .reply("https://objects.example/r.json", 200, br#"{"ok":true}"#);
        let response = f
            .service
            .get(
                HttpRequest::get("https://cdn.example/registry.json")
                    .with_header("Authorization", "Bearer abc"),
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(response.final_url, "https://objects.example/r.json");
        assert_eq!(response.json::<serde_json::Value>().unwrap()["ok"], true);
        let sent = f.transport.sent();
        assert!(sent[0].1.contains_key("Authorization"));
        assert!(
            !sent[1].1.contains_key("Authorization"),
            "credentials followed a redirect to another host"
        );

        f.transport
            .redirect("https://cdn.example/evil", "https://evil.example/payload");
        assert!(matches!(
            f.service.get(
                HttpRequest::get("https://cdn.example/evil"),
                &CancelToken::new()
            ),
            Err(HttpError::Denied { .. })
        ));
        assert_eq!(
            f.transport.sent().len(),
            3,
            "the disallowed host was contacted"
        );
    }

    #[test]
    fn api_keys_follow_a_redirect_on_their_host_but_not_to_another() {
        // No hosts: any host, as for a module whose server is a setting (It's a Plan's).
        let f = fixture(&[]);
        f.transport.redirect_with(
            "https://plan.example/api/projects/MKT",
            "https://plan.example/api/projects/acme.MKT",
            308,
        );
        f.transport.redirect_with(
            "https://plan.example/api/projects/acme.MKT",
            "https://elsewhere.example/api/projects/acme.MKT",
            307,
        );
        f.transport.reply(
            "https://elsewhere.example/api/projects/acme.MKT",
            200,
            b"{}",
        );
        let response = f
            .service
            .get(
                HttpRequest::get("https://plan.example/api/projects/MKT")
                    .with_header("x-api-key", "iap-key-0123")
                    .with_header("Accept", "application/json"),
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(
            response.final_url,
            "https://elsewhere.example/api/projects/acme.MKT"
        );
        let sent = f.transport.sent();
        assert_eq!(sent.len(), 3);
        for (url, headers) in &sent[..2] {
            assert_eq!(
                headers.get("x-api-key").map(String::as_str),
                Some("iap-key-0123"),
                "the key was dropped on its own host, at {url}"
            );
        }
        assert!(
            !sent[2]
                .1
                .keys()
                .any(|name| name.eq_ignore_ascii_case("x-api-key")),
            "the API key followed a redirect to another host"
        );
        assert_eq!(
            sent[2].1.get("Accept").map(String::as_str),
            Some("application/json"),
            "only credentials are dropped"
        );
    }

    #[test]
    fn sends_requests_with_a_body_and_follows_redirects_as_browsers_do() {
        let f = fixture(&["api.example"]);
        f.transport
            .reply("https://api.example/issues/1/comments", 201, br#"{"id":9}"#);
        let response = f
            .service
            .send(
                HttpRequest::post("https://api.example/issues/1/comments")
                    .with_json(&serde_json::json!({ "body": "hi" })),
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(response.status, 201);
        assert_eq!(
            f.transport.bodies()[0],
            (HttpMethod::Post, Some(br#"{"body":"hi"}"#.to_vec()))
        );
        assert_eq!(
            f.transport.sent()[0]
                .1
                .get("Content-Type")
                .map(String::as_str),
            Some("application/json")
        );

        // A 308 repeats the request where it points; a 303 fetches that place instead.
        f.transport.redirect_with(
            "https://api.example/old/labels",
            "https://api.example/new/labels",
            308,
        );
        f.transport
            .reply("https://api.example/new/labels", 200, b"[]");
        f.service
            .send(
                HttpRequest::patch("https://api.example/old/labels").with_body("x"),
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(
            f.transport.bodies()[1..],
            [
                (HttpMethod::Patch, Some(b"x".to_vec())),
                (HttpMethod::Patch, Some(b"x".to_vec())),
            ]
        );
        f.transport
            .redirect_with("https://api.example/form", "https://api.example/done", 303);
        f.transport.reply("https://api.example/done", 200, b"ok");
        f.service
            .send(
                HttpRequest::post("https://api.example/form").with_json(&serde_json::json!({})),
                &CancelToken::new(),
            )
            .unwrap();
        let bodies = f.transport.bodies();
        assert_eq!(bodies[bodies.len() - 1], (HttpMethod::Get, None));
        assert!(
            !f.transport
                .sent()
                .last()
                .unwrap()
                .1
                .contains_key("Content-Type"),
            "the GET doesn't say it has a JSON body"
        );

        // get() takes GETs only, and send() keeps to the module's hosts.
        assert!(matches!(
            f.service.get(
                HttpRequest::delete("https://api.example/x"),
                &CancelToken::new()
            ),
            Err(HttpError::Denied { .. })
        ));
        let before = f.transport.sent().len();
        assert!(matches!(
            f.service.send(
                HttpRequest::post("https://evil.example/x"),
                &CancelToken::new()
            ),
            Err(HttpError::Denied { .. })
        ));
        assert_eq!(f.transport.sent().len(), before);
    }

    #[test]
    fn only_https_and_allowed_hosts_are_fetched() {
        let f = fixture(&["cdn.example"]);
        assert!(matches!(
            f.service.get(
                HttpRequest::get("http://cdn.example/x"),
                &CancelToken::new()
            ),
            Err(HttpError::InvalidUrl { .. })
        ));
        assert!(matches!(
            f.service.get(
                HttpRequest::get("https://other.example/x"),
                &CancelToken::new()
            ),
            Err(HttpError::Denied { .. })
        ));
        assert!(f.transport.sent().is_empty());
    }

    #[test]
    fn responses_are_bounded() {
        let f = fixture(&["cdn.example"]);
        f.transport.reply("https://cdn.example/big", 200, &[0; 100]);
        assert!(matches!(
            f.service.get(
                HttpRequest::get("https://cdn.example/big").with_max_bytes(10),
                &CancelToken::new()
            ),
            Err(HttpError::TooLarge { limit: 10, .. })
        ));
        let missing = f
            .service
            .get(
                HttpRequest::get("https://cdn.example/missing"),
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(missing.status, 404);
    }

    fn assert_no_partial_files(destination: &std::path::Path) {
        for entry in fs::read_dir(destination.parent().unwrap()).unwrap() {
            assert_ne!(entry.unwrap().path().extension(), Some("part".as_ref()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn downloads_do_not_follow_a_preexisting_partial_file_symlink() {
        let f = fixture(&["cdn.example"]);
        f.transport.reply("https://cdn.example/x", 200, b"new");
        let outside = f._home.path().join("other");
        fs::write(&outside, b"original").unwrap();
        let cache = f.storage.cache_dir().unwrap();
        std::os::unix::fs::symlink(&outside, cache.join("x.part")).unwrap();
        f.service
            .download_file(
                DownloadRequest::new("https://cdn.example/x", cache.join("x")),
                &NoProgress,
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(fs::read(&outside).unwrap(), b"original");
        assert_eq!(fs::read(cache.join("x")).unwrap(), b"new");
    }

    #[test]
    fn cancelling_on_the_final_report_preserves_the_previous_file() {
        let f = fixture(&["cdn.example"]);
        // With an empty body the only progress reports are the first and last.
        f.transport.reply("https://cdn.example/x", 200, b"");
        let destination = f.storage.cache_dir().unwrap().join("x");
        fs::write(&destination, b"original").unwrap();
        let cancel = CancelToken::new();
        let reports = Mutex::new(0);
        let result = f.service.download_file(
            DownloadRequest::new("https://cdn.example/x", &destination),
            &|_| {
                let mut reports = reports.lock().unwrap();
                *reports += 1;
                if *reports == 2 {
                    cancel.cancel();
                }
            },
            &cancel,
        );
        assert_eq!(result, Err(HttpError::Cancelled));
        assert_eq!(fs::read(&destination).unwrap(), b"original");
        assert_no_partial_files(&destination);
    }

    #[test]
    fn downloads_are_verified_before_they_land() {
        let f = fixture(&["cdn.example"]);
        let payload = b"agent binary".to_vec();
        f.transport
            .reply("https://cdn.example/agent.tar.gz", 200, &payload);
        let data = f.storage.data_dir().unwrap();
        let destination = data.join("versions/1.0/agent.tar.gz");

        let reports = Mutex::new(Vec::new());
        let progress = |report: ProgressReport| reports.lock().unwrap().push(report.completed);
        let outcome = f
            .service
            .download_file(
                DownloadRequest::new("https://cdn.example/agent.tar.gz", &destination)
                    .with_checksum(Checksum::Sha256Hex(sha256_hex(&payload).to_uppercase()))
                    .with_expected_size(payload.len() as u64),
                &progress,
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(outcome.bytes, payload.len() as u64);
        assert_eq!(fs::read(&destination).unwrap(), payload);
        assert_no_partial_files(&destination);
        assert_eq!(
            reports.lock().unwrap().last(),
            Some(&(payload.len() as u64))
        );

        let other = data.join("other.tar.gz");
        let err = f
            .service
            .download_file(
                DownloadRequest::new("https://cdn.example/agent.tar.gz", &other)
                    .with_checksum(Checksum::Sha256Hex(sha256_hex(b"something else"))),
                &NoProgress,
                &CancelToken::new(),
            )
            .unwrap_err();
        assert!(matches!(err, HttpError::ChecksumMismatch { .. }), "{err}");
        assert!(!other.exists());
        assert_no_partial_files(&other);

        let err = f
            .service
            .download_file(
                DownloadRequest::new("https://cdn.example/agent.tar.gz", &other)
                    .with_expected_size(3),
                &NoProgress,
                &CancelToken::new(),
            )
            .unwrap_err();
        assert!(matches!(err, HttpError::SizeMismatch { .. }), "{err}");
        assert!(!other.exists());
    }

    #[test]
    fn sri_checksums_use_the_strongest_hash() {
        let f = fixture(&["registry.npmjs.org"]);
        let payload = b"package tarball".to_vec();
        f.transport
            .reply("https://registry.npmjs.org/pkg.tgz", 200, &payload);
        let sha512 = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(&payload));
        let cache = f.storage.cache_dir().unwrap();
        let good = format!("sha256-AAAA sha512-{sha512}");
        f.service
            .download_file(
                DownloadRequest::new("https://registry.npmjs.org/pkg.tgz", cache.join("a.tgz"))
                    .with_checksum(Checksum::Sri(good)),
                &NoProgress,
                &CancelToken::new(),
            )
            .unwrap();

        let wrong = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(b"x"));
        let correct_sha256 =
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&payload));
        let err = f
            .service
            .download_file(
                DownloadRequest::new("https://registry.npmjs.org/pkg.tgz", cache.join("b.tgz"))
                    .with_checksum(Checksum::Sri(format!(
                        "sha256-{correct_sha256} sha512-{wrong}"
                    ))),
                &NoProgress,
                &CancelToken::new(),
            )
            .unwrap_err();
        assert!(matches!(err, HttpError::ChecksumMismatch { .. }), "{err}");
    }

    #[test]
    fn downloads_stay_inside_the_modules_storage() {
        let f = fixture(&["cdn.example"]);
        f.transport.reply("https://cdn.example/x", 200, b"x");
        let outside = tempfile::tempdir().unwrap();
        assert!(matches!(
            f.service.download_file(
                DownloadRequest::new("https://cdn.example/x", outside.path().join("x")),
                &NoProgress,
                &CancelToken::new()
            ),
            Err(HttpError::Denied { .. })
        ));
        assert!(f.transport.sent().is_empty());
    }

    #[test]
    fn cancelled_downloads_leave_nothing_behind() {
        let f = fixture(&["cdn.example"]);
        f.transport.reply("https://cdn.example/x", 200, &[1; 1000]);
        let cancel = CancelToken::new();
        cancel.cancel();
        let destination = f.storage.cache_dir().unwrap().join("x");
        assert!(matches!(
            f.service.download_file(
                DownloadRequest::new("https://cdn.example/x", &destination),
                &NoProgress,
                &cancel
            ),
            Err(HttpError::Cancelled)
        ));
        assert!(!destination.exists());
        assert_no_partial_files(&destination);
    }

    #[test]
    fn redirect_locations_resolve_against_the_url_that_sent_them() {
        let base = "https://cdn.example/a/b/file.json?x=1";
        assert_eq!(
            resolve_redirect(base, "https://other.example/y"),
            "https://other.example/y"
        );
        assert_eq!(
            resolve_redirect(base, "/root.json"),
            "https://cdn.example/root.json"
        );
        assert_eq!(
            resolve_redirect(base, "sibling.json"),
            "https://cdn.example/a/b/sibling.json"
        );
        assert_eq!(
            resolve_redirect(base, "//mirror.example/z"),
            "https://mirror.example/z"
        );
        assert_eq!(
            resolve_redirect("https://cdn.example", "x"),
            "https://cdn.example/x"
        );
    }
}
