//! Issues as GitHub's REST API returns them (`/repos/{owner}/{repo}/issues` and the issue
//! search).

use std::collections::BTreeSet;

use factory_module_api::issues::{ISSUE_NUMBER_LIMIT, Issue, normalize_handle};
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

/// One issue from GitHub's REST API.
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
    /// Whether this is an issue of `repo` rather than a pull request or another repository's
    /// issue (which a raw search query naming another `repo:` could bring in).
    fn is_issue_of(&self, repo: &str) -> bool {
        self.pull_request.is_none()
            && self.number < ISSUE_NUMBER_LIMIT
            && self.repository_url.as_deref().is_none_or(|url| {
                url.trim_end_matches('/')
                    .to_ascii_lowercase()
                    .ends_with(&format!("/repos/{}", repo.to_ascii_lowercase()))
            })
    }

    fn into_issue(self, repo: &str) -> Issue {
        let url = match self.html_url {
            Some(url) if !url.trim().is_empty() => url,
            _ => format!("https://github.com/{repo}/issues/{}", self.number),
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
            .with_state(if self.state.trim().is_empty() {
                "OPEN".to_owned()
            } else {
                self.state.trim().to_ascii_uppercase()
            })
            .with_labels(
                self.labels
                    .into_iter()
                    .map(|label| label.into_name().trim().to_owned())
                    .filter(|label| !label.is_empty()),
            )
            .with_comments_count(self.comments.map(RawComments::count).unwrap_or(0))
            .with_author_trusted(trusted);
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
        for item in items {
            if item.is_issue_of(repo) && self.seen.insert(item.number) {
                self.issues.push(item.into_issue(repo));
            }
        }
    }
}

/// The issues in a JSON array from `/repos/{owner}/{repo}/issues`, leaving out pull requests and
/// other repositories' issues.
pub(crate) fn parse_issue_page(repo: &str, raw: &str) -> Result<Vec<RawIssue>, String> {
    serde_json::from_str(raw)
        .map_err(|err| format!("Failed to parse GitHub's answer: {err}"))
        .map(|items: Vec<RawIssue>| {
            items
                .into_iter()
                .filter(|item| item.is_issue_of(repo))
                .collect()
        })
}

/// A page of GitHub's issue search.
pub(crate) fn parse_search_page(raw: &str) -> Result<RawSearchPage, String> {
    serde_json::from_str(raw).map_err(|err| format!("Failed to parse GitHub's answer: {err}"))
}
