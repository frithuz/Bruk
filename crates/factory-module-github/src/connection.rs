//! Reaching GitHub: the user's `gh` for the GitHub CLI sign-in, the REST API for a token.

use std::path::{Path, PathBuf};

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError,
    issues::IssueProject,
    secret::SecretString,
    services::{
        HttpError, HttpMethod, HttpRequest, HttpResponse, LogLevel, ProcessError, ProcessSpec,
    },
};
use serde_json::{Value, json};

use crate::{API_HOST, settings};

/// How long one `gh` call or API request may take.
const CALL_TIMEOUT_SECS: u64 = 60;

/// `gh`'s verbose output, which would print request headers, tokens included.
const GH_DEBUG_ENV_VARS: [&str; 2] = ["GH_DEBUG", "DEBUG"];

/// Where an issue is moved by [`Connection::set_status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Open,
    Closed,
    NotPlanned,
}

impl Status {
    pub(crate) const NAMES: &'static str = "`open`, `closed` or `not_planned`";

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw
            .trim()
            .to_ascii_lowercase()
            .replace([' ', '-'], "_")
            .as_str()
        {
            "open" | "reopen" | "reopened" => Some(Self::Open),
            "closed" | "close" | "completed" | "done" => Some(Self::Closed),
            "not_planned" => Some(Self::NotPlanned),
            _ => None,
        }
    }
}

/// A signed-in way to reach GitHub for one call.
pub(crate) enum Connection {
    /// The user's `gh`, at this path.
    Cli { gh: PathBuf },
    /// A personal access token, for the REST API.
    Token { token: SecretString },
}

impl Connection {
    /// The project's sign-in: `gh` found on the login shell's `PATH`, or the picked token read
    /// from Bruk's secrets.
    pub(crate) fn open(ctx: &ModuleContext, project: &IssueProject) -> Result<Self, ModuleError> {
        if project.text_setting(settings::SIGN_IN) == Some(settings::SIGN_IN_TOKEN) {
            let Some(reference) = project.text_setting(settings::TOKEN) else {
                return Err(ModuleError::invalid_input(
                    "No personal access token is picked for this project. Pick one under Project Settings › Issues & intake, or sign in with the GitHub CLI.",
                ));
            };
            let Some(token) = ctx.secrets().get_picked(reference)? else {
                return Err(ModuleError::invalid_input(
                    "The personal access token picked for this project is no longer in Settings › Secrets. Pick another under Project Settings › Issues & intake.",
                ));
            };
            if token.expose().trim().is_empty() {
                return Err(ModuleError::invalid_input(
                    "The personal access token picked for this project is empty. Replace it in Settings › Secrets.",
                ));
            }
            return Ok(Self::Token { token });
        }
        let path = ctx
            .process()
            .login_shell_path()
            .map_err(ModuleError::from)?;
        match find_gh(&path) {
            Some(gh) => Ok(Self::Cli { gh }),
            None => Err(ModuleError::other(
                "GitHub CLI ('gh') was not found on PATH. Install it from https://cli.github.com and sign in with `gh auth login`.",
            )),
        }
    }

    /// GETs `endpoint` (`repos/acme/api/issues`) with `query`, and returns the body.
    pub(crate) fn get(
        &self,
        ctx: &ModuleContext,
        endpoint: &str,
        query: &[(&str, String)],
        cancel: &CancelToken,
    ) -> Result<String, ModuleError> {
        match self {
            Self::Cli { gh } => {
                let mut args = vec![
                    "api".to_owned(),
                    "--method".to_owned(),
                    "GET".to_owned(),
                    endpoint.to_owned(),
                ];
                for (key, value) in query {
                    // `-f` takes the value as it is; `-F` would read a file for one starting
                    // with `@`.
                    args.push("-f".to_owned());
                    args.push(format!("{key}={value}"));
                }
                run_gh(ctx, gh, args, &format!("gh api {endpoint}"), cancel)
            }
            Self::Token { token } => {
                let response = rest(ctx, token, HttpMethod::Get, endpoint, query, None, cancel)
                    .map_err(ModuleError::from)?;
                response
                    .text()
                    .map(str::to_owned)
                    .map_err(ModuleError::from)
            }
        }
    }

    pub(crate) fn comment(
        &self,
        ctx: &ModuleContext,
        repo: &str,
        issue: u32,
        body: &str,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        match self {
            Self::Cli { gh } => run_gh(
                ctx,
                gh,
                issue_args("comment", issue, repo, &["--body", body]),
                "gh issue comment",
                cancel,
            )
            .map(drop),
            Self::Token { token } => rest(
                ctx,
                token,
                HttpMethod::Post,
                &format!("repos/{repo}/issues/{issue}/comments"),
                &[],
                Some(json!({ "body": body })),
                cancel,
            )
            .map(drop)
            .map_err(ModuleError::from),
        }
    }

    pub(crate) fn add_label(
        &self,
        ctx: &ModuleContext,
        repo: &str,
        issue: u32,
        label: &str,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        match self {
            Self::Cli { gh } => run_gh(
                ctx,
                gh,
                issue_args("edit", issue, repo, &["--add-label", label]),
                "gh issue edit",
                cancel,
            )
            .map(drop),
            Self::Token { token } => rest(
                ctx,
                token,
                HttpMethod::Post,
                &format!("repos/{repo}/issues/{issue}/labels"),
                &[],
                Some(json!({ "labels": [label] })),
                cancel,
            )
            .map(drop)
            .map_err(ModuleError::from),
        }
    }

    pub(crate) fn remove_label(
        &self,
        ctx: &ModuleContext,
        repo: &str,
        issue: u32,
        label: &str,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        match self {
            Self::Cli { gh } => run_gh(
                ctx,
                gh,
                issue_args("edit", issue, repo, &["--remove-label", label]),
                "gh issue edit",
                cancel,
            )
            .map(drop),
            Self::Token { token } => {
                let endpoint = format!(
                    "repos/{repo}/issues/{issue}/labels/{}",
                    percent_encode(label)
                );
                match rest(ctx, token, HttpMethod::Delete, &endpoint, &[], None, cancel) {
                    // The issue doesn't have the label: there is nothing to remove.
                    Err(ApiError::Status { status: 404, .. }) => Ok(()),
                    other => other.map(drop).map_err(ModuleError::from),
                }
            }
        }
    }

    pub(crate) fn set_pull_request_open(
        &self,
        ctx: &ModuleContext,
        repo: &str,
        number: u32,
        open: bool,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        match self {
            Self::Cli { gh } => {
                let command = if open { "reopen" } else { "close" };
                run_gh(
                    ctx,
                    gh,
                    vec![
                        "pr".into(),
                        command.into(),
                        number.to_string(),
                        "--repo".into(),
                        repo.into(),
                    ],
                    &format!("gh pr {command}"),
                    cancel,
                )
                .map(drop)
            }
            Self::Token { token } => {
                let state = if open { "open" } else { "closed" };
                rest(
                    ctx,
                    token,
                    HttpMethod::Patch,
                    &format!("repos/{repo}/pulls/{number}"),
                    &[],
                    Some(json!({ "state": state })),
                    cancel,
                )
                .map(drop)
                .map_err(ModuleError::from)
            }
        }
    }

    pub(crate) fn set_status(
        &self,
        ctx: &ModuleContext,
        repo: &str,
        issue: u32,
        status: Status,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        match self {
            Self::Cli { gh } => {
                let (command, extra): (&str, &[&str]) = match status {
                    Status::Open => ("reopen", &[]),
                    Status::Closed => ("close", &["--reason", "completed"]),
                    Status::NotPlanned => ("close", &["--reason", "not planned"]),
                };
                run_gh(
                    ctx,
                    gh,
                    issue_args(command, issue, repo, extra),
                    &format!("gh issue {command}"),
                    cancel,
                )
                .map(drop)
            }
            Self::Token { token } => {
                let body = match status {
                    Status::Open => json!({ "state": "open" }),
                    Status::Closed => json!({ "state": "closed", "state_reason": "completed" }),
                    Status::NotPlanned => {
                        json!({ "state": "closed", "state_reason": "not_planned" })
                    }
                };
                rest(
                    ctx,
                    token,
                    HttpMethod::Patch,
                    &format!("repos/{repo}/issues/{issue}"),
                    &[],
                    Some(body),
                    cancel,
                )
                .map(drop)
                .map_err(ModuleError::from)
            }
        }
    }
}

/// The first `gh` that is an executable file in one of `path`'s folders.
fn find_gh(path: &[PathBuf]) -> Option<PathBuf> {
    path.iter()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(if cfg!(windows) { "gh.exe" } else { "gh" }))
        .find(|candidate| is_executable_file(candidate))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn issue_args(command: &str, issue: u32, repo: &str, extra: &[&str]) -> Vec<String> {
    let mut args = vec![
        "issue".to_owned(),
        command.to_owned(),
        issue.to_string(),
        "--repo".to_owned(),
        repo.to_owned(),
    ];
    args.extend(extra.iter().map(|arg| (*arg).to_owned()));
    args
}

/// Runs `gh` without prompts or verbose output, and returns what it printed. `command` names
/// the call in errors.
fn run_gh(
    ctx: &ModuleContext,
    gh: &Path,
    args: Vec<String>,
    command: &str,
    cancel: &CancelToken,
) -> Result<String, ModuleError> {
    let mut spec = ProcessSpec::new(gh)
        .with_args(args)
        .with_env("GH_PROMPT_DISABLED", "1")
        .with_timeout_secs(CALL_TIMEOUT_SECS);
    for var in GH_DEBUG_ENV_VARS {
        spec = spec.with_env_remove(var);
    }
    // Only fixed subcommands. The display name for "gh api" also contains a path.
    let label = if command.starts_with("gh api ") {
        "gh api"
    } else {
        command
    };
    let output = ctx.process().run(spec, cancel).inspect_err(|_| {
        ctx.log().log(LogLevel::Warn, "issues", &format!("github.gh.failed command={label:?} exit=unavailable"));
    }).map_err(|err| match err {
        ProcessError::Cancelled => ModuleError::Cancelled,
        ProcessError::NotFound { .. } => ModuleError::other(
            "GitHub CLI ('gh') was not found on PATH. Install it from https://cli.github.com and sign in with `gh auth login`.",
        ),
        ProcessError::Denied { .. } => ModuleError::from(err),
        other => ModuleError::other(format!("GitHub CLI command `{command}` failed: {other}")),
    })?;
    if output.success() {
        Ok(output.stdout)
    } else {
        ctx.log().log(
            LogLevel::Warn,
            "issues",
            &format!(
                "github.gh.failed command={label:?} exit={:?} signal={:?}",
                output.status.code, output.status.signal
            ),
        );
        Err(classify_gh_failure(command, &output.stderr, &output.stdout))
    }
}

/// Turns a failed `gh` run into an error that says whether signing in is the problem.
fn classify_gh_failure(command: &str, stderr: &str, stdout: &str) -> ModuleError {
    let raw = if !stderr.trim().is_empty() {
        stderr
    } else if !stdout.trim().is_empty() {
        stdout
    } else {
        "command exited with a non-zero status"
    };
    let compact = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    let lower = compact.to_ascii_lowercase();
    if lower.contains("gh auth login")
        || lower.contains("not logged into")
        || lower.contains("http 401")
        || lower.contains("bad credentials")
        || lower.contains("authentication")
        || lower.contains("gh_token")
    {
        ModuleError::other(format!("GitHub authentication failed: {compact}"))
    } else {
        ModuleError::other(format!("GitHub CLI command `{command}` failed: {compact}"))
    }
}

/// Why a REST call failed.
#[derive(Debug)]
enum ApiError {
    /// GitHub answered with a status that isn't a success.
    Status {
        status: u16,
        method: HttpMethod,
        endpoint: String,
        message: String,
    },
    Module(ModuleError),
}

impl From<ApiError> for ModuleError {
    fn from(err: ApiError) -> Self {
        match err {
            ApiError::Module(err) => err,
            ApiError::Status {
                status,
                method,
                endpoint,
                message,
            } => {
                let detail = if message.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {message}")
                };
                if status == 401 || message.to_ascii_lowercase().contains("bad credentials") {
                    ModuleError::other(format!("GitHub authentication failed: {detail}"))
                } else {
                    ModuleError::other(format!(
                        "GitHub API request `{method} {endpoint}` failed: {detail}"
                    ))
                }
            }
        }
    }
}

impl From<ModuleError> for ApiError {
    fn from(err: ModuleError) -> Self {
        Self::Module(err)
    }
}

impl From<HttpError> for ApiError {
    fn from(err: HttpError) -> Self {
        Self::Module(match err {
            HttpError::Cancelled => ModuleError::Cancelled,
            other => ModuleError::from(other),
        })
    }
}

/// Calls GitHub's REST API with the token.
fn rest(
    ctx: &ModuleContext,
    token: &SecretString,
    method: HttpMethod,
    endpoint: &str,
    query: &[(&str, String)],
    body: Option<Value>,
    cancel: &CancelToken,
) -> Result<HttpResponse, ApiError> {
    let mut url = format!("https://{API_HOST}/{endpoint}");
    if !query.is_empty() {
        let encoded: Vec<String> = query
            .iter()
            .map(|(key, value)| format!("{}={}", percent_encode(key), percent_encode(value)))
            .collect();
        url.push('?');
        url.push_str(&encoded.join("&"));
    }
    let mut request = HttpRequest::new(method, url)
        .with_header("Accept", "application/vnd.github+json")
        .with_header("X-GitHub-Api-Version", "2022-11-28")
        .with_header("Authorization", format!("Bearer {}", token.expose().trim()))
        .with_timeout_secs(CALL_TIMEOUT_SECS);
    if let Some(body) = body {
        request = request.with_json(&body);
    }
    // Dynamic path segments can include a label supplied by a workflow.
    let route = match endpoint.split('/').collect::<Vec<_>>().as_slice() {
        ["search", "issues"] => "search/issues",
        ["repos", _, _, "issues", _, "comments"] => "issues/comments",
        ["repos", _, _, "issues", _, "labels", ..] => "issues/labels",
        ["repos", _, _, "issues", ..] => "issues",
        ["repos", _, _, "pulls", ..] => "pulls",
        _ => "other",
    };
    let response = ctx.http().send(request, cancel).inspect_err(|_| {
        ctx.log().log(
            LogLevel::Warn,
            "issues",
            &format!("github.request.failed method={method} endpoint={route} status=unavailable"),
        );
    })?;
    if response.is_success() {
        return Ok(response);
    }
    let numeric_header = |key| {
        response
            .header(key)
            .and_then(|s| s.parse::<u64>().ok())
            .map_or_else(|| "-".to_owned(), |n| n.to_string())
    };
    ctx.log().log(LogLevel::Warn, "issues",
        &format!("github.request.failed method={method} endpoint={route} status={} ratelimit_remaining={} reset={}",
            response.status, numeric_header("x-ratelimit-remaining"), numeric_header("x-ratelimit-reset")));
    let message = response
        .json::<Value>()
        .ok()
        .and_then(|value| value.get("message")?.as_str().map(str::to_owned))
        .or_else(|| response.text().ok().map(|text| text.trim().to_owned()))
        .unwrap_or_default();
    Err(ApiError::Status {
        status: response.status,
        method,
        endpoint: endpoint.to_owned(),
        message,
    })
}

/// `raw` percent-encoded for a URL's path segment or query: everything but ASCII letters, digits
/// and `-._~`.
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
