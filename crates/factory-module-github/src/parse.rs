//! Issues and pull requests from GitHub’s REST API.

use std::collections::BTreeSet;

use factory_module_api::ModuleError;
use factory_module_api::issues::{
    ISSUE_NUMBER_LIMIT, Issue, PullRequest, TrackerState, WorkKind, WorkTarget, normalize_handle,
};
use serde::Deserialize;

use crate::TRUSTED_AUTHOR_ASSOCIATIONS;

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawLabel {
    Named { name: String },
    Plain(String),
}

impl RawLabel {
    fn into_name(self) -> String {
        match self {
            Self::Named { name } | Self::Plain(name) => name,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawUser {
    Actor { login: String },
    Plain(String),
}

impl RawUser {
    fn into_login(self) -> String {
        match self {
            Self::Actor { login } | Self::Plain(login) => normalize_handle(&login),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawMilestone {
    Object { title: String },
    Plain(String),
}

impl RawMilestone {
    fn into_title(self) -> String {
        match self {
            Self::Object { title } | Self::Plain(title) => title.trim().to_owned(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawComments {
    List(Vec<serde_json::Value>),
    Count(u32),
}

impl RawComments {
    fn count(self) -> u32 {
        match self {
            Self::List(items) => items.len() as u32,
            Self::Count(n) => n,
        }
    }
}

#[derive(Debug, Deserialize)]
struct Head {
    #[serde(default, rename = "ref")]
    branch: String,
    #[serde(default)]
    sha: String,
}

#[derive(Debug, Deserialize)]
struct Base {
    #[serde(default, rename = "ref")]
    branch: String,
}

/// GitHub returns shared fields on issues, search hits and full pull requests.
#[derive(Debug, Deserialize)]
pub(crate) struct RawIssue {
    number: u32,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    labels: Vec<RawLabel>,
    #[serde(default)]
    assignees: Option<Vec<RawUser>>,
    #[serde(default)]
    user: Option<RawUser>,
    #[serde(default)]
    milestone: Option<RawMilestone>,
    #[serde(default)]
    comments: Option<RawComments>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    state: String,
    state_reason: Option<String>,
    closed_at: Option<String>,
    // Only the pulls endpoint supplies the Git details.
    head: Option<Head>,
    base: Option<Base>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    merged: bool,
    merged_at: Option<String>,
    #[serde(default)]
    author_association: Option<String>,
    /// The API address of the issue's repository (`https://api.github.com/repos/acme/api`).
    #[serde(default)]
    repository_url: Option<String>,
    /// Set only on pull requests, which GitHub's issue endpoints return too.
    #[serde(default)]
    pull_request: Option<serde_json::Value>,
}

impl RawIssue {
    fn is_issue_of(&self, repo: &str) -> bool {
        !self.is_pull_request() && self.belongs_to(repo)
    }

    fn is_pull_request(&self) -> bool {
        self.pull_request.is_some() || self.head.is_some() || self.base.is_some()
    }

    /// A raw search query naming another repository can return unrelated items.
    fn belongs_to(&self, repo: &str) -> bool {
        self.number < ISSUE_NUMBER_LIMIT
            && self.repository_url.as_deref().is_none_or(|url| {
                url.trim_end_matches('/')
                    .to_ascii_lowercase()
                    .ends_with(&format!("/repos/{}", repo.to_ascii_lowercase()))
            })
    }

    fn into_pull_request(mut self, repo: &str) -> Result<Issue, String> {
        let Some((head, base)) = self
            .head
            .take()
            .zip(self.base.take())
            .filter(|(head, base)| {
                !head.branch.is_empty() && !head.sha.is_empty() && !base.branch.is_empty()
            })
        else {
            return Err(format!(
                "Missing Git details for GitHub pull request #{}",
                self.number
            ));
        };
        // GitHub exposes this ref on the target repository even for a fork.
        let pull = PullRequest::new(
            head.branch,
            base.branch,
            head.sha,
            self.draft,
            format!("refs/pull/{}/head", self.number),
        );
        Ok(self.into_issue(repo, Some(pull)))
    }

    fn into_issue(self, repo: &str, pull: Option<PullRequest>) -> Issue {
        let path = if pull.is_some() { "pull" } else { "issues" };
        let state = self.state.trim().to_ascii_uppercase();
        let tracker_state = if pull.is_some() && (self.merged || self.merged_at.is_some()) {
            TrackerState::new("merged", "Merged", true)
        } else if state != "CLOSED" {
            TrackerState::new("open", "Open", false)
        } else if pull.is_some() {
            TrackerState::new("closed", "Closed", true)
        } else if self.state_reason.as_deref() == Some("not_planned") {
            TrackerState::new("not_planned", "Not planned", true)
        } else {
            TrackerState::new("completed", "Completed", true)
        };
        let completed_at = match tracker_state.id.as_str() {
            "merged" => self.merged_at.or(self.closed_at),
            "open" => None,
            _ => self.closed_at,
        };
        let url = match self.html_url {
            Some(url) if !url.trim().is_empty() => url,
            _ => format!("https://github.com/{repo}/{path}/{}", self.number),
        };
        let trusted = self
            .author_association
            .as_deref()
            .is_some_and(|association| {
                TRUSTED_AUTHOR_ASSOCIATIONS
                    .iter()
                    .any(|trusted| association.trim().eq_ignore_ascii_case(trusted))
            });
        let mut issue = Issue::new(self.number, self.title.trim(), url)
            .with_body(self.body.unwrap_or_default().trim())
            .with_state(if state.is_empty() {
                "OPEN".to_owned()
            } else {
                state
            })
            .with_tracker_state(tracker_state)
            .with_labels(
                self.labels
                    .into_iter()
                    .map(|label| label.into_name().trim().to_owned())
                    .filter(|label| !label.is_empty()),
            )
            .with_comments_count(self.comments.map(RawComments::count).unwrap_or(0))
            .with_author_trusted(trusted);
        if let Some(at) = completed_at {
            issue = issue.with_completed_at(at);
        }
        if let Some(pull) = pull {
            issue = issue.with_pull_request(pull);
        }
        for assignee in self.assignees.unwrap_or_default() {
            let login = assignee.into_login();
            if !login.is_empty() {
                issue = issue.with_assignee(login);
            }
        }
        if let Some(author) = self.user.map(RawUser::into_login).filter(|a| !a.is_empty()) {
            issue = issue.with_author(author);
        }
        if let Some(milestone) = self
            .milestone
            .map(RawMilestone::into_title)
            .filter(|m| !m.is_empty())
        {
            issue = issue.with_milestone(milestone);
        }
        if let Some(created) = self.created_at {
            issue = issue.with_created_at(created);
        }
        if let Some(updated) = self.updated_at {
            issue = issue.with_updated_at(updated);
        }
        issue
    }
}

/// A detail response must identify the requested item and explicitly report its state.
pub(crate) fn parse_work(repo: &str, target: WorkTarget, raw: &str) -> Result<Issue, ModuleError> {
    let item: RawIssue = serde_json::from_str(raw).map_err(|err| {
        ModuleError::other(format!(
            "Failed to parse GitHub work #{}: {err}",
            target.number
        ))
    })?;
    if item.number != target.number
        || !item.belongs_to(repo)
        || (target.kind == WorkKind::Issue && item.is_pull_request())
    {
        return Err(ModuleError::other(format!(
            "Expected GitHub {} {repo}#{}",
            target.kind.as_str(),
            target.number
        )));
    }
    let known_state = matches!(
        item.state.trim().to_ascii_lowercase().as_str(),
        "open" | "closed"
    );
    let issue = match target.kind {
        WorkKind::Issue => item.into_issue(repo, None),
        WorkKind::PullRequest => item.into_pull_request(repo).map_err(ModuleError::other)?,
    };
    let valid_completion = match issue.completed_at.as_deref() {
        Some(at) => issue.state == "CLOSED" && chrono::DateTime::parse_from_rfc3339(at).is_ok(),
        None => {
            issue.state == "OPEN"
                && !issue
                    .tracker_state
                    .as_ref()
                    .is_some_and(|state| state.is_final)
        }
    };
    if !known_state || !valid_completion {
        return Err(ModuleError::other(format!(
            "Unclear state for GitHub work {repo}#{}",
            target.number
        )));
    }
    Ok(issue)
}

/// One page of GitHub's issue search.
#[derive(Debug, Deserialize)]
pub(crate) struct RawSearchPage {
    #[serde(default)]
    pub(crate) total_count: u64,
    #[serde(default)]
    pub(crate) incomplete_results: bool,
    #[serde(default)]
    pub(crate) items: Vec<RawIssue>,
}

/// The issues collected from pages read one after another, each once.
#[derive(Default)]
pub(crate) struct IssuePages {
    pub(crate) issues: Vec<Issue>,
    seen: BTreeSet<u32>,
}

impl IssuePages {
    pub(crate) fn add(&mut self, repo: &str, items: Vec<RawIssue>) {
        self.extend(issues_of(repo, items));
    }

    /// Search normally supplies only a pull_request marker. Resolve each match
    /// once, using the configured repository rather than URLs from search.
    pub(crate) fn add_pull_requests(
        &mut self,
        repo: &str,
        items: Vec<RawIssue>,
        mut fetch: impl FnMut(u32) -> Result<String, ModuleError>,
    ) -> Result<(), ModuleError> {
        for item in items {
            let number = item.number;
            if !item.is_pull_request() || !item.belongs_to(repo) || !self.seen.insert(number) {
                continue;
            }
            let pull = if let Ok(pull) = item.into_pull_request(repo) {
                pull
            } else {
                parse_work(
                    repo,
                    WorkTarget {
                        kind: WorkKind::PullRequest,
                        number,
                    },
                    &fetch(number)?,
                )?
            };
            self.issues.push(pull);
        }
        Ok(())
    }

    pub(crate) fn extend(&mut self, items: impl IntoIterator<Item = Issue>) {
        self.issues.extend(
            items
                .into_iter()
                .filter(|item| self.seen.insert(item.number)),
        );
    }
}

/// Count the full page before filtering so skipped rows cannot end pagination early.
pub(crate) fn parse_issue_page(repo: &str, raw: &str) -> Result<(usize, Vec<Issue>), String> {
    let items = parse_items(raw)?;
    let count = items.len();
    Ok((count, issues_of(repo, items).collect()))
}

fn issues_of(repo: &str, items: Vec<RawIssue>) -> impl Iterator<Item = Issue> {
    items
        .into_iter()
        .filter(|item| item.is_issue_of(repo))
        .map(|item| item.into_issue(repo, None))
}

fn parse_items(raw: &str) -> Result<Vec<RawIssue>, String> {
    serde_json::from_str(raw).map_err(|err| format!("Failed to parse GitHub's answer: {err}"))
}

/// A page of GitHub's issue search.
pub(crate) fn parse_search_page(raw: &str) -> Result<RawSearchPage, String> {
    serde_json::from_str(raw).map_err(|err| format!("Failed to parse GitHub's answer: {err}"))
}

/// Full pull requests from `/repos/{owner}/{repo}/pulls`.
pub(crate) fn parse_pull_request_page(
    repo: &str,
    raw: &str,
) -> Result<(usize, Vec<Issue>), String> {
    let items = parse_items(raw)?;
    let count = items.len();
    let pulls = items
        .into_iter()
        .filter(|item| item.number < ISSUE_NUMBER_LIMIT)
        .map(|item| item.into_pull_request(repo))
        .collect::<Result<_, _>>()?;
    Ok((count, pulls))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const REPO: &str = "acme/api";
    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn pull(number: u32, source: &str, draft: bool) -> serde_json::Value {
        json!({
            "number": number, "title": " Update docs ", "state": "open",
            "user": {"login": "sam"}, "labels": [{"name": "docs"}],
            "author_association": "MEMBER", "draft": draft,
            "head": {"ref": "docs/readme", "sha": SHA, "repo": {"full_name": source}},
            "base": {"ref": "main", "repo": {"full_name": REPO}},
            "merged_at": null
        })
    }

    #[test]
    fn reads_same_repository_and_fork_heads_from_the_project_remote() {
        let raw = json!([pull(7, REPO, false), pull(8, "sam/api", true)]).to_string();
        let (_, items) = parse_pull_request_page(REPO, &raw).unwrap();
        assert_eq!(items.len(), 2);
        for (item, number, draft) in [(&items[0], 7, false), (&items[1], 8, true)] {
            assert_eq!(item.number, number);
            assert_eq!(item.title, "Update docs");
            assert_eq!(item.author.as_deref(), Some("sam"));
            assert!(item.author_trusted);
            assert_eq!(item.labels, ["docs"]);
            assert_eq!(
                item.url,
                format!("https://github.com/acme/api/pull/{number}")
            );
            assert_eq!(
                item.tracker_state,
                Some(TrackerState::new("open", "Open", false))
            );
            assert_eq!(
                item.pull_request,
                Some(PullRequest::new(
                    "docs/readme",
                    "main",
                    SHA,
                    draft,
                    format!("refs/pull/{number}/head")
                ))
            );
        }
        assert!(parse_issue_page(REPO, &raw).unwrap().1.is_empty());
    }

    #[test]
    fn distinguishes_merged_pulls_from_unmerged_closures() {
        let mut closed = pull(7, REPO, false);
        closed["state"] = json!("closed");
        let mut merged = closed.clone();
        merged["merged_at"] = json!("2026-12-01T12:00:00Z");
        let mut detail = closed.clone();
        detail["merged"] = json!(true);
        let raw = json!([closed, merged, detail]).to_string();
        let (_, items) = parse_pull_request_page(REPO, &raw).unwrap();
        assert_eq!(
            items[0].tracker_state,
            Some(TrackerState::new("closed", "Closed", true))
        );
        for item in &items[1..] {
            assert_eq!(item.state, "CLOSED");
            assert_eq!(
                item.tracker_state,
                Some(TrackerState::new("merged", "Merged", true))
            );
        }
    }

    #[test]
    fn issue_search_keeps_closure_reasons_and_skips_pull_requests() {
        let raw = json!({"items": [
            {"number": 1, "state": "closed", "state_reason": "completed"},
            {"number": 2, "state": "closed", "state_reason": "not_planned"},
            {"number": 3, "state": "open", "state_reason": "reopened"},
            {"number": 4, "state": "open", "pull_request": {}}
        ]});
        let mut pages = IssuePages::default();
        pages.add(REPO, parse_search_page(&raw.to_string()).unwrap().items);
        assert_eq!(pages.issues.len(), 3);
        for (item, state) in pages.issues.iter().zip([
            TrackerState::new("completed", "Completed", true),
            TrackerState::new("not_planned", "Not planned", true),
            TrackerState::new("open", "Open", false),
        ]) {
            assert_eq!(item.tracker_state.as_ref(), Some(&state));
            assert!(item.pull_request.is_none());
        }
        assert!(parse_pull_request_page(REPO, &raw["items"].to_string()).is_err());
    }
}
