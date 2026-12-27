//! It's a Plan's REST API, at `<server>/api`, reached only through the host's HTTP service and
//! only on the server that's set.

use std::{cell::Cell, time::Duration};

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError,
    secret::SecretString,
    services::{HttpError, HttpMethod, HttpRequest, HttpResponse, LogLevel},
};
use serde_json::{Value, json};

use crate::{
    API_PATH, LOG_TARGET, MAX_RATE_LIMIT_WAIT_SECS,
    config::Server,
    trust::{MEMBERS_PAGE_SIZE, members_forbidden},
};

/// Waits out a rate limit: blocks for the duration unless the token is cancelled first, and says
/// whether it was.
pub(crate) type Pause = dyn Fn(&CancelToken, Duration) -> bool + Send + Sync;

/// The [`Pause`] calls use outside tests.
pub(crate) fn wait_out(cancel: &CancelToken, wait: Duration) -> bool {
    cancel.wait_timeout(wait)
}

/// How long one request may take.
const REQUEST_TIMEOUT_SECS: u64 = 30;

/// One of the API's routes, and what its errors mean.
pub(crate) struct Route {
    method: HttpMethod,
    /// After `/api`, with its segments percent-encoded (`/projects/acme.MKT`).
    path: String,
    /// What the request sends, as JSON.
    body: Option<Value>,
    /// What a 403 says the key can't do (`"read the project"`).
    action: String,
    /// What a 404 means.
    missing: String,
    /// Whether a 404 here means the server isn't It's a Plan, for a route every It's a Plan has.
    probe: bool,
    /// What a 403 means, when it means more than that the key can't do `action`.
    forbidden: Option<String>,
    /// What a 409 with each `code` means here, before what it means on any route.
    conflicts: Vec<(&'static str, String)>,
}

impl Route {
    /// A route with no body, whose 403s and 409s mean what they mean on any route.
    fn new(method: HttpMethod, path: String, action: &str, missing: String) -> Self {
        Self {
            method,
            path,
            body: None,
            action: action.to_owned(),
            missing,
            probe: false,
            forbidden: None,
            conflicts: Vec::new(),
        }
    }

    /// `GET /me`: who the key acts as.
    pub(crate) fn me() -> Self {
        Self {
            probe: true,
            ..Self::new(
                HttpMethod::Get,
                "/me".to_owned(),
                "say who it acts as",
                String::new(),
            )
        }
    }

    /// `GET /projects/{projectKey}`: the project's setup, and what the key may do in it.
    pub(crate) fn project(project: &str) -> Self {
        Self::new(
            HttpMethod::Get,
            format!("/projects/{}", percent_encode(project)),
            "read the project",
            format!("No project {project} that this key can read."),
        )
    }

    /// `GET /projects?permissions=true`: the projects the key's owner is a member of, as an array,
    /// each with what the key may do in it. Every It's a Plan has it, so a 404 means the server
    /// isn't one.
    pub(crate) fn projects() -> Self {
        Self {
            probe: true,
            ..Self::new(
                HttpMethod::Get,
                "/projects?permissions=true".to_owned(),
                "list projects",
                String::new(),
            )
        }
    }

    /// `GET /projects/{projectKey}/issues?…`: one page of the project's issues, those `query`
    /// asks for. It gives neither an issue's description nor who created it.
    pub(crate) fn issues(project: &str, query: &[(&str, String)]) -> Self {
        let query: Vec<String> = query
            .iter()
            .map(|(name, value)| format!("{name}={}", encode_query_value(value)))
            .collect();
        Self::new(
            HttpMethod::Get,
            format!(
                "/projects/{}/issues?{}",
                percent_encode(project),
                query.join("&")
            ),
            "list the issues",
            format!("No project {project} that this key can read."),
        )
    }

    /// `GET /projects/{projectKey}/issues/{sequenceNumber}`: one issue, with its description and
    /// who created it, but not when it was completed. `key` is the project's key (`MKT`).
    pub(crate) fn issue(project: &str, key: &str, number: u64) -> Self {
        Self::new(
            HttpMethod::Get,
            format!("/projects/{}/issues/{number}", percent_encode(project)),
            "read the issues",
            format!("{key}-{number} is no longer in {project}."),
        )
    }

    /// `POST /issues/{issueId}/comments`: comments `body` on the issue whose internal id is `id`,
    /// which people know as `identifier` (`MKT-12`).
    pub(crate) fn comment(id: u64, identifier: &str, body: &str) -> Self {
        Self {
            body: Some(json!({ "body": body })),
            ..Self::new(
                HttpMethod::Post,
                format!("/issues/{id}/comments"),
                "comment on issues",
                format!("{identifier} is no longer in It's a Plan."),
            )
        }
    }

    /// `POST /projects/{projectKey}/labels`: makes a label called `name` in `project`. A 409 means
    /// the project has one by that name already.
    pub(crate) fn create_label(project: &str, name: &str) -> Self {
        Self {
            body: Some(json!({ "name": name })),
            ..Self::new(
                HttpMethod::Post,
                format!("/projects/{}/labels", percent_encode(project)),
                "create labels",
                format!("No project {project} that this key can read."),
            )
        }
    }

    /// `PATCH /issues/{issueId}`: sets what `changes` holds on the issue whose internal id is `id`,
    /// which people know as `identifier` (`MKT-12`).
    pub(crate) fn update_issue(id: u64, identifier: &str, changes: Value) -> Self {
        Self {
            body: Some(changes),
            ..Self::new(
                HttpMethod::Patch,
                format!("/issues/{id}"),
                "change issues",
                format!("{identifier} is no longer in It's a Plan."),
            )
        }
    }

    /// The route, with a 409 whose code is `code` meaning `message`.
    pub(crate) fn with_conflict(mut self, code: &'static str, message: String) -> Self {
        self.conflicts.push((code, message));
        self
    }

    /// `GET /projects/{projectKey}/members?kind=human&page=…`: one page of the project's people,
    /// with their roles, [`MEMBERS_PAGE_SIZE`] at a time. It takes a key whose owner has
    /// `members_manage.read` in the project.
    pub(crate) fn members(project: &str, page: u32) -> Self {
        Self {
            forbidden: Some(members_forbidden(project)),
            ..Self::new(
                HttpMethod::Get,
                format!(
                    "/projects/{}/members?kind=human&page={page}&pageSize={MEMBERS_PAGE_SIZE}",
                    percent_encode(project)
                ),
                "read the project's members",
                format!("No project {project} that this key can read."),
            )
        }
    }

    /// The path from the server's root (`/api/me`), for messages and log lines.
    fn shown(&self) -> String {
        format!("{API_PATH}{}", self.path)
    }
}

/// Why a call didn't give an answer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ApiError {
    /// No answer: the server couldn't be reached or didn't answer in time, the host refused the
    /// request, or the call was cancelled.
    Http { host: String, error: HttpError },
    /// It's a Plan answered with an error; `message` says what it means for people.
    Status { status: u16, message: String },
    /// It's a Plan is limiting the key's requests. `retry_after` is how many seconds it asked for,
    /// when it said.
    RateLimited { retry_after: Option<u64> },
    /// The server answered, but not as It's a Plan does.
    NotItsAPlan { host: String, base: String },
    /// `GET /me` says the key doesn't sign anyone in: it's wrong or revoked, or its account is
    /// deactivated.
    NotSignedIn { host: String },
    /// The answer isn't the issue that was asked for; `message` says so for people.
    WrongIssue { message: String },
}

impl ApiError {
    pub(crate) fn is_cancelled(&self) -> bool {
        matches!(
            self,
            Self::Http {
                error: HttpError::Cancelled,
                ..
            }
        )
    }

    /// Whether It's a Plan refused the key: it's no longer accepted, or can't do this any more.
    pub(crate) fn is_refused(&self) -> bool {
        matches!(
            self,
            Self::Status {
                status: 401 | 403,
                ..
            } | Self::NotSignedIn { .. }
        )
    }

    /// What went wrong, for people.
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Http {
                error: HttpError::Cancelled,
                ..
            } => "Cancelled.".to_owned(),
            Self::Http {
                host,
                error: HttpError::TimedOut { .. },
            } => format!("It's a Plan at {host} didn't answer in time."),
            Self::Http {
                host,
                error: HttpError::Network { message, .. },
            } => sentence(&format!("Couldn't reach It's a Plan at {host}: {message}")),
            Self::Http { error, .. } => sentence(&capitalized(&error.to_string())),
            Self::Status { message, .. } | Self::WrongIssue { message } => message.clone(),
            Self::RateLimited { retry_after } => format!(
                "It's a Plan is limiting this API key's requests: try again {}.",
                retry_after.map_or_else(|| "in a minute".to_owned(), describe_wait)
            ),
            Self::NotItsAPlan { host, base } => format!(
                "{host} doesn't answer like an It's a Plan server. Check its address: the API should be at {base}{API_PATH}."
            ),
            Self::NotSignedIn { host } => format!(
                "It's a Plan at {host} doesn't accept this API key: it's wrong or revoked, or its owner's account is deactivated."
            ),
        }
    }

    /// The error a call gives: what people can fix in the settings (the key, its permissions, the
    /// project, the address) is their input, the rest is It's a Plan's.
    pub(crate) fn into_module_error(self) -> ModuleError {
        match self {
            Self::Http {
                error: HttpError::Cancelled,
                ..
            } => ModuleError::Cancelled,
            Self::Http {
                error: error @ HttpError::Denied { .. },
                ..
            } => ModuleError::from(error),
            Self::Status {
                status: 401 | 403 | 404,
                ..
            }
            | Self::NotItsAPlan { .. }
            | Self::NotSignedIn { .. } => ModuleError::invalid_input(self.describe()),
            _ => ModuleError::other(self.describe()),
        }
    }
}

/// Calls the API of one server with one key.
pub(crate) struct Client<'a> {
    ctx: &'a ModuleContext,
    server: &'a Server,
    key: &'a SecretString,
    pause: &'a Pause,
    /// The project the calls are for, for messages and log lines.
    project: Option<&'a str>,
    /// Whether It's a Plan refused the key on any call.
    refused: Cell<bool>,
}

impl<'a> Client<'a> {
    pub(crate) fn new(
        ctx: &'a ModuleContext,
        server: &'a Server,
        key: &'a SecretString,
        pause: &'a Pause,
    ) -> Self {
        Self {
            ctx,
            server,
            key,
            pause,
            project: None,
            refused: Cell::new(false),
        }
    }

    /// The client, for calls about `project`.
    pub(crate) fn for_project(mut self, project: &'a str) -> Self {
        self.project = Some(project);
        self
    }

    pub(crate) fn server(&self) -> &Server {
        self.server
    }

    /// Whether It's a Plan refused the key on any call so far, as [`ApiError::is_refused`] tells.
    pub(crate) fn was_refused(&self) -> bool {
        self.refused.get()
    }

    /// The error for an answer that isn't It's a Plan's.
    pub(crate) fn not_its_a_plan(&self) -> ApiError {
        ApiError::NotItsAPlan {
            host: self.server.host().to_owned(),
            base: self.server.base().to_owned(),
        }
    }

    /// Calls `route` and returns the JSON It's a Plan answered with (`null` for an empty answer).
    /// When It's a Plan limits the key's requests and asks to wait [`MAX_RATE_LIMIT_WAIT_SECS`] or
    /// less, the call waits that long, once, and tries again.
    pub(crate) fn call(&self, route: &Route, cancel: &CancelToken) -> Result<Value, ApiError> {
        let mut waited = false;
        loop {
            let response = self.send(route, cancel)?;
            if response.status == 429 {
                let retry_after = response.header("retry-after").and_then(parse_retry_after);
                let wait = retry_after.filter(|secs| !waited && *secs <= MAX_RATE_LIMIT_WAIT_SECS);
                self.log(
                    LogLevel::Warn,
                    &format!(
                        "itsaplan.rate_limited {} method={} path={} retry_after={} then={}",
                        self.context(),
                        route.method,
                        route.shown(),
                        retry_after.map_or_else(|| "none".to_owned(), |secs| secs.to_string()),
                        if wait.is_some() { "wait" } else { "fail" },
                    ),
                );
                let Some(secs) = wait else {
                    return Err(ApiError::RateLimited { retry_after });
                };
                if (self.pause)(cancel, Duration::from_secs(secs)) {
                    return Err(ApiError::Http {
                        host: self.server.host().to_owned(),
                        error: HttpError::Cancelled,
                    });
                }
                waited = true;
                continue;
            }
            if !response.is_success() {
                let err = self.status_error(route, &response);
                if err.is_refused() {
                    self.refused.set(true);
                }
                self.log(
                    LogLevel::Warn,
                    &format!(
                        "itsaplan.request.failed {} method={} path={} status={}",
                        self.context(),
                        route.method,
                        route.shown(),
                        response.status
                    ),
                );
                return Err(err);
            }
            if response.body.iter().all(u8::is_ascii_whitespace) {
                return Ok(Value::Null);
            }
            return response.json().map_err(|_| self.not_its_a_plan());
        }
    }

    /// Sends `route` once, with the key in `x-api-key`.
    fn send(&self, route: &Route, cancel: &CancelToken) -> Result<HttpResponse, ApiError> {
        let mut request = HttpRequest::new(route.method, self.server.api_url(&route.path))
            .with_header("Accept", "application/json")
            .with_header("x-api-key", self.key.expose().trim())
            .with_timeout_secs(REQUEST_TIMEOUT_SECS);
        if let Some(body) = &route.body {
            request = request.with_json(body);
        }
        let http = self.ctx.http();
        let sent = if route.method == HttpMethod::Get {
            http.get(request, cancel)
        } else {
            http.send(request, cancel)
        };
        sent.map_err(|error| {
            if error != HttpError::Cancelled {
                self.log(
                    LogLevel::Warn,
                    &format!(
                        "itsaplan.request.failed {} method={} path={} err={error}",
                        self.context(),
                        route.method,
                        route.shown(),
                    ),
                );
            }
            ApiError::Http {
                host: self.server.host().to_owned(),
                error,
            }
        })
    }

    /// The error an answer with an error status (but 429) carries.
    fn status_error(&self, route: &Route, response: &HttpResponse) -> ApiError {
        let status = response.status;
        if route.probe && status == 404 {
            return self.not_its_a_plan();
        }
        let (error, code) = error_body(response);
        let project = self.project.unwrap_or("this project");
        let conflict = route
            .conflicts
            .iter()
            .find(|(known, _)| status == 409 && code.as_deref() == Some(*known))
            .map(|(_, message)| message.clone());
        let message = conflict.unwrap_or_else(|| match (status, code.as_deref()) {
            (401, _) => "It's a Plan rejected the API key.".to_owned(),
            (403, _) => match (&route.forbidden, self.project) {
                (Some(forbidden), _) => forbidden.clone(),
                (None, Some(project)) => {
                    format!("This API key can't {} in {project}.", route.action)
                }
                (None, None) => format!("This API key can't {}.", route.action),
            },
            (404, _) => route.missing.clone(),
            (409, Some("wip_limit_exceeded")) => format!(
                "That column in {project} is at its WIP limit, so It's a Plan didn't move the issue there."
            ),
            (409, Some("checklist_open")) => format!(
                "It's a Plan won't complete an issue in {project} while its checklists have open items."
            ),
            _ => match error {
                Some(error) => sentence(&format!(
                    "It's a Plan answered {} {} with HTTP {status}: {error}",
                    route.method,
                    route.shown()
                )),
                None => format!(
                    "It's a Plan answered {} {} with HTTP {status}.",
                    route.method,
                    route.shown()
                ),
            },
        });
        ApiError::Status { status, message }
    }

    /// The server's host and the project, as log lines start.
    pub(crate) fn context(&self) -> String {
        format!(
            "host={} project={}",
            self.server.host(),
            self.project.unwrap_or("-")
        )
    }

    pub(crate) fn log(&self, level: LogLevel, message: &str) {
        self.ctx.log().log(level, LOG_TARGET, message);
    }
}

/// The `error` and `code` of an error answer (`{ "error": "...", "code": "..." }`), or its text
/// when that's short and not a web page.
fn error_body(response: &HttpResponse) -> (Option<String>, Option<String>) {
    if let Ok(value) = response.json::<Value>() {
        let field = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        return (field("error"), field("code"));
    }
    let body = response.text().unwrap_or_default().trim();
    let plain = !body.is_empty() && body.len() <= 300 && !body.starts_with('<');
    (plain.then(|| body.to_owned()), None)
}

/// A `Retry-After` header's delay in seconds. Its other form, a date, gives `None`, as anything
/// else that isn't a whole number does.
pub(crate) fn parse_retry_after(value: &str) -> Option<u64> {
    value.trim().parse().ok()
}

/// When to try again, `secs` from now (`"in 2 minutes"`).
fn describe_wait(secs: u64) -> String {
    match secs {
        0 | 1 => "in a second".to_owned(),
        2..=59 => format!("in {secs} seconds"),
        _ => match secs.div_ceil(60) {
            1 => "in a minute".to_owned(),
            minutes => format!("in {minutes} minutes"),
        },
    }
}

/// `raw` percent-encoded for one segment of a URL's path: everything but ASCII letters, digits and
/// `-._~`.
pub(crate) fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `raw` percent-encoded for a query string's value: as [`percent_encode`] does, but leaving
/// `,` and `:` as they are, which a query may hold, so lists and timestamps stay readable.
fn encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~,:".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `text` ending as a sentence does.
pub(crate) fn sentence(text: &str) -> String {
    let text = text.trim_end();
    if text.ends_with(['.', '!', '?']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

/// `text` with its first letter in upper case.
pub(crate) fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
