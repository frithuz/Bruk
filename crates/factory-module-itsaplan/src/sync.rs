//! Listing a project's issues without reading the whole project: its open columns, the completed
//! ones as far back as the window goes, and each issue's details only when it's new or changed.

use std::collections::{HashMap, HashSet};

use factory_module_api::{
    CancelToken,
    issues::{ISSUE_NUMBER_LIMIT, Issue, IssueFilterClause},
    services::LogLevel,
};
use serde_json::Value;

use crate::{
    MAX_SYNCED_ISSUES,
    api::{ApiError, Client, Route},
    filters::{self, Facts, Plan},
    project::{COMPLETED_STATE, ProjectSetup, text, user_id},
    time,
    trust::Trusted,
};

/// How many issues one page of the list route holds, at most.
pub(crate) const PAGE_SIZE: usize = 500;

/// What an issue's details add to what the list route says of it: the list leaves out its
/// description and who created it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Details {
    /// The issue's `updatedAt` in the list when the details were read, so they're read again
    /// once it changes.
    updated_at: Option<String>,
    description: String,
    /// A user id.
    created_by: Option<String>,
    /// Whether It's a Plan synced it from a repository (GitHub, GitLab, Gitea, Forgejo,
    /// Bitbucket): its `source` or `repositoryIssue` is set.
    synced: bool,
}

impl Details {
    /// The details in `answer`, `GET /projects/{projectKey}/issues/{sequenceNumber}`'s, read
    /// while the list said the issue changed at `updated_at`.
    fn parse(answer: &Value, updated_at: Option<String>) -> Option<Self> {
        let issue = answer
            .get("issue")
            .filter(|issue| issue.is_object())
            .unwrap_or(answer);
        if !issue.is_object() {
            return None;
        }
        Some(Self {
            updated_at,
            description: issue["description"].as_str().unwrap_or_default().to_owned(),
            created_by: user_id(&issue["createdByUserId"]),
            synced: is_set(&issue["source"]) || is_set(&issue["repositoryIssue"]),
        })
    }
}

/// Whether `value` says something: not `null`, `false`, blank text or an empty list or object.
fn is_set(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(set) => *set,
        Value::Number(_) => true,
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// The details read so far of one project's issues, by number.
pub(crate) type DetailsCache = HashMap<u64, Details>;

/// One issue as the list route gives it.
#[derive(Debug, Clone)]
struct Listed {
    number: u64,
    /// What people know it as (`MKT-12`).
    identifier: Option<String>,
    title: String,
    /// Its column's ID, state type and name.
    column_id: Option<u64>,
    state: String,
    column: String,
    type_id: Option<u64>,
    /// User ids.
    assignee: Option<String>,
    delegate: Option<String>,
    /// The username the list gives with the assignee, for one who isn't among the project's
    /// people any more.
    assignee_username: Option<String>,
    priority: Option<String>,
    label_ids: Vec<u64>,
    created_at: Option<String>,
    updated_at: Option<String>,
    /// Set only for an issue read from a completed column.
    completed_at: Option<String>,
    archived: bool,
}

impl Listed {
    fn parse(item: &Value, setup: &ProjectSetup, requested_column: Option<u64>) -> Option<Self> {
        let number = item["sequenceNumber"].as_u64()?;
        let column_id = item["columnId"]
            .as_u64()
            .or_else(|| item["column"]["id"].as_u64())
            .or(requested_column);
        let column = column_id.and_then(|id| setup.column(id));
        Some(Self {
            number,
            identifier: text(&item["identifier"]),
            title: item["title"].as_str().unwrap_or_default().trim().to_owned(),
            column_id,
            state: column
                .map(|column| column.state.clone())
                .or_else(|| {
                    text(&item["column"]["stateType"]).map(|state| state.to_ascii_lowercase())
                })
                .unwrap_or_default(),
            column: column
                .map(|column| column.name.clone())
                .or_else(|| text(&item["column"]["name"]))
                .unwrap_or_default(),
            type_id: item["typeId"].as_u64(),
            assignee: user_id(&item["assigneeUserId"]),
            delegate: user_id(&item["delegateUserId"]),
            assignee_username: text(&item["assignee"]["username"]),
            priority: text(&item["priority"]).map(|priority| priority.to_ascii_lowercase()),
            label_ids: item["labelIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
                .collect(),
            created_at: text(&item["createdAt"]),
            updated_at: text(&item["updatedAt"]),
            completed_at: text(&item["completedAt"]),
            archived: item["archived"].as_bool() == Some(true),
        })
    }

    /// Oldest first, by when it was created.
    fn age(&self) -> (i64, u64) {
        (
            self.created_at
                .as_deref()
                .and_then(time::parse)
                .unwrap_or(i64::MAX),
            self.number,
        )
    }
}

/// What tells list entries apart, to drop those a page repeats: the issue's id.
fn entry_key(item: &Value) -> String {
    match (&item["id"], &item["sequenceNumber"]) {
        (Value::String(id), _) => id.clone(),
        (Value::Number(id), _) => id.to_string(),
        (_, Value::Number(number)) => format!("#{number}"),
        _ => item.to_string(),
    }
}

/// One sync of a project's issues.
pub(crate) struct Sync<'a> {
    pub(crate) client: &'a Client<'a>,
    /// The project's `ref` (`acme.MKT`), which the routes name it by.
    pub(crate) project: &'a str,
    pub(crate) setup: &'a ProjectSetup,
    /// The intake filters, each once and none empty.
    pub(crate) clauses: &'a [IssueFilterClause],
    /// The key's own user id, when a clause asks about `@me`.
    pub(crate) me: Option<&'a str>,
    /// Whose issues the project trusts.
    pub(crate) trusted: &'a Trusted,
    /// How many days back completed issues are read, 0 for none.
    pub(crate) completed_days: u32,
    /// Seconds since 1970.
    pub(crate) now: i64,
    pub(crate) cancel: &'a CancelToken,
}

/// What a sync found.
#[derive(Debug)]
pub(crate) struct Synced {
    pub(crate) issues: Vec<Issue>,
    /// Whether `issues` holds every open issue that passes the filters and every completed one in
    /// the window.
    pub(crate) complete: bool,
}

/// How reading is going.
struct Reading {
    /// The entries read so far.
    seen: HashSet<String>,
    complete: bool,
    /// It's a Plan limited the key's requests for longer than the module waits, so nothing more is
    /// asked this sync.
    limited: Option<ApiError>,
}

impl Reading {
    fn stop(&mut self, err: ApiError) {
        self.complete = false;
        self.limited.get_or_insert(err);
    }
}

impl Sync<'_> {
    /// Read the current issue directly, even if its column or age excludes it from intake.
    pub(crate) fn lookup(&self, number: u32) -> Result<Issue, ApiError> {
        let route = Route::issue(self.project, &self.setup.key, u64::from(number));
        let answer = self.client.call(&route, self.cancel)?;
        let item = answer.get("issue").unwrap_or(&answer);
        let invalid = || ApiError::WrongIssue {
            message: format!(
                "It's a Plan didn't return a matching issue and column for {}-{number} in {}.",
                self.setup.key, self.project
            ),
        };
        let mut listed = Listed::parse(item, self.setup, None).ok_or_else(invalid)?;
        if listed.number != u64::from(number)
            || listed.title.is_empty()
            || item["projectId"]
                .as_u64()
                .zip(self.setup.id)
                .is_some_and(|(actual, expected)| actual != expected)
            || listed
                .column_id
                .and_then(|id| self.setup.column(id))
                .is_none()
        {
            return Err(invalid());
        }
        if listed.state != COMPLETED_STATE {
            listed.completed_at = None;
        }
        let details = Details::parse(&answer, listed.updated_at.clone()).ok_or_else(invalid)?;
        Ok(self.issue(&listed, Some(&details)))
    }

    /// Lists the issues, reading details into `cache` only for issues it hasn't got or that
    /// changed since. Only a complete list without filters drops the details of issues it leaves
    /// out: a filtered one says nothing of the rest. When It's a Plan limits the key's requests
    /// part-way through for longer than the module waits, what was read so far comes back as an
    /// incomplete list, and the details read stay in `cache` for the next sync to go on from;
    /// with nothing read yet, the limit is the error.
    pub(crate) fn run(&self, cache: &mut DetailsCache) -> Result<Synced, ApiError> {
        let plan = filters::plan(self.clauses, self.setup, self.me);
        let mut reading = Reading {
            seen: HashSet::new(),
            complete: true,
            limited: None,
        };

        let mut open = Vec::new();
        for &column in &plan.open_columns {
            if reading.limited.is_some() {
                break;
            }
            let updated_from = plan.updated_from.clone();
            open.extend(self.read_column(column, &plan, updated_from, None, &mut reading)?);
        }
        open.sort_by_key(Listed::age);
        if open.len() > MAX_SYNCED_ISSUES {
            open.truncate(MAX_SYNCED_ISSUES);
            reading.complete = false;
        }

        let mut completed = Vec::new();
        let window = i64::from(self.completed_days) * 86_400;
        if window > 0 && plan.completed_can_match {
            let cutoff = self.now - window;
            let updated_from = match plan
                .updated_from
                .as_deref()
                .and_then(|day| Some((time::parse(day)?, day)))
            {
                Some((at, day)) if at > cutoff => day.to_owned(),
                _ => time::format(cutoff),
            };
            for column in self.setup.columns_in(&[COMPLETED_STATE]) {
                if reading.limited.is_some() {
                    break;
                }
                completed.extend(self.read_column(
                    column.id,
                    &plan,
                    Some(updated_from.clone()),
                    Some(cutoff),
                    &mut reading,
                )?);
            }
        }

        let mut issues = Vec::new();
        let mut details_read = 0;
        for listed in open.iter().chain(&completed) {
            let details = match cache.get(&listed.number) {
                Some(details)
                    if listed.updated_at.is_some() && details.updated_at == listed.updated_at =>
                {
                    details.clone()
                }
                _ if reading.limited.is_some() => continue,
                _ => {
                    let route = Route::issue(self.project, &self.setup.key, listed.number);
                    match self.client.call(&route, self.cancel) {
                        Ok(answer) => {
                            let Some(details) = Details::parse(&answer, listed.updated_at.clone())
                            else {
                                return Err(self.client.not_its_a_plan());
                            };
                            details_read += 1;
                            cache.insert(listed.number, details.clone());
                            details
                        }
                        // Deleted or moved since the list was read.
                        Err(ApiError::Status { status: 404, .. }) => {
                            reading.complete = false;
                            continue;
                        }
                        Err(err @ ApiError::RateLimited { .. }) => {
                            reading.stop(err);
                            continue;
                        }
                        Err(err) => return Err(err),
                    }
                }
            };
            if let Some(issue) = self.check(listed, Some(&details)) {
                issues.push(issue);
            }
        }

        if let Some(err) = reading.limited {
            if issues.is_empty() {
                return Err(err);
            }
            self.client.log(
                LogLevel::Warn,
                &format!(
                    "itsaplan.issues.partial {} reason=rate_limited issues={} details_read={details_read}",
                    self.client.context(),
                    issues.len()
                ),
            );
        } else if reading.complete && self.clauses.is_empty() {
            let listed: HashSet<u64> = open
                .iter()
                .chain(&completed)
                .map(|listed| listed.number)
                .collect();
            cache.retain(|number, _| listed.contains(number));
        }
        let completed_count = issues.iter().filter(|issue| issue.is_completed()).count();
        let trusted_count = issues
            .iter()
            .filter(|issue| !issue.is_completed() && issue.author_trusted)
            .count();
        self.client.log(
            LogLevel::Info,
            &format!(
                "itsaplan.issues.fetched {} open={} trusted={trusted_count} completed={completed_count} details_read={details_read} complete={}",
                self.client.context(),
                issues.len() - completed_count,
                reading.complete
            ),
        );
        Ok(Synced {
            issues,
            complete: reading.complete,
        })
    }

    /// Reads one column's issues, oldest first, a page at a time, and keeps those that pass the
    /// clauses the list can tell: an open column's at most until [`MAX_SYNCED_ISSUES`] pass, a
    /// completed one's (`completed_since` set) only those completed since then. A full page
    /// is followed by the next, from the last issue's `createdAt` on, dropping issues read
    /// already; one that adds none (more than a page created at once) stops the column, as an
    /// incomplete read.
    fn read_column(
        &self,
        column: u64,
        plan: &Plan,
        updated_from: Option<String>,
        completed_since: Option<i64>,
        reading: &mut Reading,
    ) -> Result<Vec<Listed>, ApiError> {
        let mut kept = Vec::new();
        let mut created_from = plan.created_from.clone();
        loop {
            let mut query: Vec<(&str, String)> = vec![("columnId", column.to_string())];
            query.extend(plan.params.iter().cloned());
            if let Some(from) = &created_from {
                query.push(("createdFrom", from.clone()));
            }
            if let Some(from) = &updated_from {
                query.push(("updatedFrom", from.clone()));
            }
            query.extend([
                ("sort", "created".to_owned()),
                ("dir", "asc".to_owned()),
                ("limit", PAGE_SIZE.to_string()),
            ]);
            let answer = match self
                .client
                .call(&Route::issues(self.project, &query), self.cancel)
            {
                Ok(answer) => answer,
                Err(err @ ApiError::RateLimited { .. }) => {
                    reading.stop(err);
                    return Ok(kept);
                }
                Err(err) => return Err(err),
            };
            let Some(items) = answer.as_array().or_else(|| answer["issues"].as_array()) else {
                return Err(self.client.not_its_a_plan());
            };
            let mut added = 0;
            for item in items {
                if !reading.seen.insert(entry_key(item)) {
                    continue;
                }
                added += 1;
                let Some(mut listed) = Listed::parse(item, self.setup, Some(column)) else {
                    continue;
                };
                if listed.archived {
                    continue;
                }
                if listed.number >= u64::from(ISSUE_NUMBER_LIMIT) {
                    self.client.log(
                        LogLevel::Warn,
                        &format!(
                            "itsaplan.issue.skipped {} number={} reason=number_too_large",
                            self.client.context(),
                            listed.number
                        ),
                    );
                    continue;
                }
                match completed_since {
                    None => listed.completed_at = None,
                    Some(cutoff) => {
                        let in_window = listed
                            .completed_at
                            .as_deref()
                            .and_then(time::parse)
                            .is_some_and(|at| at >= cutoff);
                        if !in_window {
                            continue;
                        }
                    }
                }
                if self.check(&listed, None).is_some() {
                    kept.push(listed);
                }
            }
            if items.len() < PAGE_SIZE {
                return Ok(kept);
            }
            let last = items.last().and_then(|item| text(&item["createdAt"]));
            let Some(last) = last.filter(|_| added > 0) else {
                self.client.log(
                    LogLevel::Warn,
                    &format!(
                        "itsaplan.issues.stuck {} column={column} created_from={}",
                        self.client.context(),
                        created_from.as_deref().unwrap_or("-")
                    ),
                );
                reading.complete = false;
                return Ok(kept);
            };
            if completed_since.is_none() && kept.len() >= MAX_SYNCED_ISSUES {
                reading.complete = false;
                return Ok(kept);
            }
            created_from = Some(last);
        }
    }

    /// The issue Bruk gets, when it passes the clauses the module can check now: before its
    /// details are read (`details` is `None`), those that don't need them; after, the rest.
    fn check(&self, listed: &Listed, details: Option<&Details>) -> Option<Issue> {
        let issue = self.issue(listed, details);
        let facts = Facts {
            state: &listed.state,
            column: &listed.column,
            issue_type: listed.type_id.and_then(|id| self.setup.type_name(id)),
            priority: listed.priority.as_deref(),
            assignee: listed.assignee.as_deref(),
            delegate: listed.delegate.as_deref(),
            author: details.and_then(|details| details.created_by.as_deref()),
            completed: listed.completed_at.is_some(),
        };
        self.clauses
            .iter()
            .filter(|clause| filters::needs_details(clause) == details.is_some())
            .all(|clause| filters::passes(clause, &issue, &facts, self.setup, self.me))
            .then_some(issue)
    }

    /// What people know `listed` as: its `identifier`, or else the project's key and its number
    /// (`MKT-12`), as It's a Plan names it.
    fn identifier(&self, listed: &Listed) -> String {
        listed
            .identifier
            .clone()
            .unwrap_or_else(|| format!("{}-{}", self.setup.key, listed.number))
    }

    fn issue(&self, listed: &Listed, details: Option<&Details>) -> Issue {
        let server = self.client.server();
        let mut issue = Issue::new(
            listed.number as u32,
            listed.title.clone(),
            self.setup.issue_url(server, listed.number),
        )
        .with_state(listed.state.clone())
        .with_labels(
            listed
                .label_ids
                .iter()
                .filter_map(|id| self.setup.label_name(*id))
                .map(str::to_owned),
        )
        .with_comments_count(0)
        .with_key(self.identifier(listed))
        .with_author_trusted(details.is_some_and(|details| {
            self.trusted
                .covers(self.setup, details.created_by.as_deref(), details.synced)
        }));
        if let Some(column) = listed.column_id.and_then(|id| self.setup.column(id)) {
            issue = issue.with_tracker_state(column.tracker_state());
        }
        if let Some(assignee) = &listed.assignee {
            issue = issue.with_assignee(
                self.setup
                    .handle(assignee, listed.assignee_username.as_deref()),
            );
        }
        if let Some(details) = details {
            issue = issue.with_body(details.description.clone());
            if let Some(author) = &details.created_by {
                issue = issue.with_author(self.setup.handle(author, None));
            }
        }
        if let Some(at) = &listed.created_at {
            issue = issue.with_created_at(at.clone());
        }
        if let Some(at) = &listed.updated_at {
            issue = issue.with_updated_at(at.clone());
        }
        if let Some(at) = &listed.completed_at {
            issue = issue.with_completed_at(at.clone());
        }
        issue
    }
}
