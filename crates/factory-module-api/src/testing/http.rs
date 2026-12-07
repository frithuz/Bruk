//! HTTP answered from fixtures.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs,
    path::{Component, PathBuf},
    sync::Mutex,
    time::Duration,
};

use super::{Changes, lock};
use crate::{
    CancelToken, ProgressReport, ProgressSink,
    services::{
        Checksum, DEFAULT_MAX_RESPONSE_BYTES, DownloadOutcome, DownloadRequest, HttpError,
        HttpMethod, HttpRequest, HttpResponse, HttpService,
    },
};

/// The response a [`FakeHttpService`] gives for one URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpFixture {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    /// The checksum the body really has, as far as the test is concerned. A download whose
    /// requested checksum differs fails with [`HttpError::ChecksumMismatch`]; with `None`, any
    /// requested checksum is accepted.
    pub checksum: Option<Checksum>,
}

impl HttpFixture {
    /// HTTP 200 with `body`.
    pub fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self::status(200).with_body(body)
    }

    /// HTTP 200 with `value` as the JSON body.
    pub fn json(value: &serde_json::Value) -> Self {
        Self::ok(value.to_string()).with_header("content-type", "application/json")
    }

    /// An empty response with `status`.
    pub fn status(status: u16) -> Self {
        Self {
            status,
            headers: BTreeMap::new(),
            body: Vec::new(),
            checksum: None,
        }
    }

    #[must_use]
    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    #[must_use]
    pub fn with_checksum(mut self, checksum: Checksum) -> Self {
        self.checksum = Some(checksum);
        self
    }
}

#[derive(Default)]
struct State {
    fixtures: HashMap<String, HttpFixture>,
    method_fixtures: HashMap<(HttpMethod, String), HttpFixture>,
    /// Fixtures each answering one request, in the order they were queued.
    queued: HashMap<(HttpMethod, String), VecDeque<HttpFixture>>,
    failures: HashMap<String, HttpError>,
    checksum_failures: HashSet<String>,
    requests: Vec<HttpRequest>,
    downloads: Vec<DownloadRequest>,
    download_roots: Option<Vec<PathBuf>>,
}

/// An [`HttpService`] for tests, answering from fixtures registered per URL, or per method and
/// URL ([`FakeHttpService::respond_to`]), and from fixtures that answer one request each, in turn
/// ([`FakeHttpService::respond_once`]). A URL without one fails with [`HttpError::Network`].
///
/// Downloads behave like the host's: size limits and checksums are checked before anything is
/// written, the file is written to a `.part` file and renamed into place, and progress is
/// reported in bytes. A test waits for requests made from another thread with
/// [`FakeHttpService::wait_for_requests`].
#[derive(Default)]
pub struct FakeHttpService {
    state: Mutex<State>,
    changes: Changes,
}

impl FakeHttpService {
    pub fn new() -> Self {
        Self::default()
    }

    /// Refuses downloads outside these folders, as the host refuses them outside the module's
    /// storage. [`TestHost`](super::TestHost) sets the module's data and cache folders.
    pub fn restrict_downloads_to(&self, roots: impl IntoIterator<Item = PathBuf>) {
        lock(&self.state).download_roots = Some(roots.into_iter().collect());
    }

    pub fn respond(&self, url: impl Into<String>, fixture: HttpFixture) {
        let url = url.into();
        let mut state = lock(&self.state);
        state.failures.remove(&url);
        state.fixtures.insert(url, fixture);
    }

    /// Answers `method` requests to `url` with `fixture`, before any fixture for the URL alone.
    pub fn respond_to(&self, method: HttpMethod, url: impl Into<String>, fixture: HttpFixture) {
        let url = url.into();
        let mut state = lock(&self.state);
        state.failures.remove(&url);
        state.method_fixtures.insert((method, url), fixture);
    }

    /// Answers the next `method` request to `url` with `fixture`, once, before the URL's other
    /// fixtures. Fixtures queued for the same method and URL answer one request each, in the order
    /// they were queued, so a test can script a call that is tried again (a 429, then a 200).
    pub fn respond_once(&self, method: HttpMethod, url: impl Into<String>, fixture: HttpFixture) {
        let url = url.into();
        let mut state = lock(&self.state);
        state.failures.remove(&url);
        state
            .queued
            .entry((method, url))
            .or_default()
            .push_back(fixture);
    }

    /// Fails requests and downloads of `url` with `error`.
    pub fn fail(&self, url: impl Into<String>, error: HttpError) {
        lock(&self.state).failures.insert(url.into(), error);
    }

    /// Fails downloads of `url` that ask for a checksum with [`HttpError::ChecksumMismatch`].
    pub fn fail_checksum(&self, url: impl Into<String>) {
        lock(&self.state).checksum_failures.insert(url.into());
    }

    /// Every [`HttpService::get`] and [`HttpService::send`] so far, in order.
    pub fn requests(&self) -> Vec<HttpRequest> {
        lock(&self.state).requests.clone()
    }

    /// Every [`HttpService::download_file`] so far, in order.
    pub fn downloads(&self) -> Vec<DownloadRequest> {
        lock(&self.state).downloads.clone()
    }

    /// Waits up to `timeout` until `count` [`HttpService::get`]s and [`HttpService::send`]s have
    /// been made, counting those made already, and says whether they were.
    pub fn wait_for_requests(&self, count: usize, timeout: Duration) -> bool {
        self.changes
            .wait_until(timeout, || lock(&self.state).requests.len() >= count)
    }

    fn record(&self, request: &HttpRequest) {
        lock(&self.state).requests.push(request.clone());
        self.changes.note();
    }

    fn fixture(&self, url: &str) -> Result<HttpFixture, HttpError> {
        self.fixture_for(HttpMethod::Get, url)
    }

    fn fixture_for(&self, method: HttpMethod, url: &str) -> Result<HttpFixture, HttpError> {
        let mut state = lock(&self.state);
        if let Some(error) = state.failures.get(url) {
            return Err(error.clone());
        }
        let key = (method, url.to_owned());
        if let Some(fixture) = state.queued.get_mut(&key).and_then(VecDeque::pop_front) {
            return Ok(fixture);
        }
        state
            .method_fixtures
            .get(&key)
            .or_else(|| state.fixtures.get(url))
            .cloned()
            .ok_or_else(|| HttpError::Network {
                url: url.to_owned(),
                message: "the test host has no response for this URL".to_owned(),
            })
    }

    fn check_destination(&self, request: &DownloadRequest) -> Result<(), HttpError> {
        let destination = &request.destination;
        let outside = |why: &str| HttpError::Denied {
            reason: format!("can't download to {}: {why}", destination.display()),
        };
        if !destination.is_absolute() {
            return Err(outside("the path isn't absolute"));
        }
        if destination
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(outside("the path contains `..`"));
        }
        if destination.file_name().is_none() {
            return Err(outside("the path has no file name"));
        }
        let state = lock(&self.state);
        if let Some(roots) = &state.download_roots
            && !roots.iter().any(|root| destination.starts_with(root))
        {
            return Err(outside("it is outside the module's data and cache folders"));
        }
        Ok(())
    }
}

fn io_error(err: std::io::Error) -> HttpError {
    HttpError::Io {
        message: err.to_string(),
    }
}

impl HttpService for FakeHttpService {
    fn get(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        if request.method != HttpMethod::Get {
            self.record(&request);
            return Err(HttpError::Denied {
                reason: format!(
                    "a {} request has to go through HttpService::send",
                    request.method
                ),
            });
        }
        self.send(request, cancel)
    }

    fn send(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        self.record(&request);
        if cancel.is_cancelled() {
            return Err(HttpError::Cancelled);
        }
        let fixture = self.fixture_for(request.method, &request.url)?;
        let limit = request.max_bytes.unwrap_or(DEFAULT_MAX_RESPONSE_BYTES);
        if fixture.body.len() as u64 > limit {
            return Err(HttpError::TooLarge {
                url: request.url,
                limit,
            });
        }
        let mut response = HttpResponse::new(fixture.status, request.url, fixture.body);
        response.headers = fixture.headers;
        Ok(response)
    }

    fn download_file(
        &self,
        request: DownloadRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<DownloadOutcome, HttpError> {
        lock(&self.state).downloads.push(request.clone());
        if cancel.is_cancelled() {
            return Err(HttpError::Cancelled);
        }
        self.check_destination(&request)?;
        let fixture = self.fixture(&request.url)?;
        let url = request.url.clone();
        if !(200..300).contains(&fixture.status) {
            return Err(HttpError::Status {
                url,
                status: fixture.status,
            });
        }

        let size = fixture.body.len() as u64;
        if let Some(limit) = request.max_bytes.filter(|limit| size > *limit) {
            return Err(HttpError::TooLarge { url, limit });
        }
        if let Some(expected) = request.expected_size.filter(|expected| size != *expected) {
            return Err(HttpError::SizeMismatch {
                url,
                expected,
                actual: size,
            });
        }
        if let Some(expected) = &request.checksum {
            let simulated = lock(&self.state).checksum_failures.contains(&url);
            let actual = match &fixture.checksum {
                _ if simulated => Some("<simulated mismatch>".to_owned()),
                Some(actual) if actual != expected => Some(actual.to_string()),
                _ => None,
            };
            if let Some(actual) = actual {
                return Err(HttpError::ChecksumMismatch {
                    url,
                    expected: expected.to_string(),
                    actual,
                });
            }
        }

        let name = request
            .destination
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let phase = format!("Downloading {name}");
        for quarter in 1..=4 {
            if cancel.is_cancelled() {
                return Err(HttpError::Cancelled);
            }
            progress.report(ProgressReport::bytes(
                &phase,
                size * quarter / 4,
                Some(size),
            ));
        }

        if let Some(parent) = request.destination.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        let part = request.destination.with_file_name(format!("{name}.part"));
        fs::write(&part, &fixture.body).map_err(io_error)?;
        fs::rename(&part, &request.destination).map_err(io_error)?;
        Ok(DownloadOutcome::new(request.destination, size))
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread};

    use super::*;

    #[test]
    fn waits_for_requests_end_once_they_are_made() {
        let http = Arc::new(FakeHttpService::new());
        assert!(http.wait_for_requests(0, Duration::ZERO));
        assert!(!http.wait_for_requests(1, Duration::from_millis(1)));

        let client = {
            let http = http.clone();
            thread::spawn(move || {
                for _ in 0..2 {
                    let _ = http.get(
                        HttpRequest::get("https://example.com/a"),
                        &CancelToken::new(),
                    );
                }
            })
        };
        assert!(http.wait_for_requests(2, Duration::from_secs(30)));
        client.join().unwrap();
        assert_eq!(http.requests().len(), 2);
    }

    #[test]
    fn queued_fixtures_answer_once_each_in_turn_before_the_standing_one() {
        let http = FakeHttpService::new();
        let url = "https://example.com/limited";
        http.respond(url, HttpFixture::ok("standing"));
        http.respond_once(
            HttpMethod::Get,
            url,
            HttpFixture::status(429).with_header("Retry-After", "1"),
        );
        http.respond_once(HttpMethod::Get, url, HttpFixture::ok("second"));
        http.respond_once(HttpMethod::Post, url, HttpFixture::status(409));
        let cancel = CancelToken::new();
        let get = || http.get(HttpRequest::get(url), &cancel).unwrap();

        let first = get();
        assert_eq!(first.status, 429);
        assert_eq!(first.header("retry-after"), Some("1"));
        assert_eq!(get().text().unwrap(), "second");
        assert_eq!(get().text().unwrap(), "standing");
        assert_eq!(get().text().unwrap(), "standing");
        // A fixture queued for another method waits for a request with that method.
        assert_eq!(
            http.send(HttpRequest::post(url), &cancel).unwrap().status,
            409
        );
        assert_eq!(
            http.send(HttpRequest::post(url), &cancel)
                .unwrap()
                .text()
                .unwrap(),
            "standing"
        );
    }
}
