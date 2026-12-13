//! The GitHub source.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use factory_module_api::{
    CancelToken, IssueSourceId, ModuleContext, ModuleError,
    issues::{
        Issue, IssueFilterClause, IssueFilterQualifier, IssueList, IssueProject,
        IssueSourceDescriptor, IssueSourceProvider, TrackerState, WorkKind, WorkTarget,
    },
    services::LogLevel,
    settings::{
        Field, FieldCondition, FieldKind, FieldProblem, SelectChoice, SettingsSchema,
        SettingsSection,
    },
};

use crate::{
    DEFAULT_COMPLETED_DAYS, MAX_COMPLETED_DAYS, MAX_SYNCED_ISSUES, SOURCE_ID,
    connection::{Connection, Status},
    parse::{IssuePages, parse_issue_page, parse_pull_request_page, parse_search_page, parse_work},
    qualifiers::{filter_qualifiers, search_query},
    repo::{normalize_repo_slug, parse_repo_slug},
    settings,
};

/// Issues read per page.
const ISSUES_PER_PAGE: usize = 100;

/// One repository's issues and pull requests.
pub struct GitHubSource {
    _private: (),
}

impl GitHubSource {
    pub fn new() -> Self {
        Self { _private: () }
    }
}

impl Default for GitHubSource {
    fn default() -> Self {
        Self::new()
    }
}

/// The project's repository as `owner/repo`.
fn repo_of(project: &IssueProject) -> Result<String, ModuleError> {
    let Some(raw) = project.text_setting(settings::REPOSITORY) else {
        return Err(ModuleError::invalid_input(
            "Set the GitHub repository (owner/repo) under Project Settings › Issues & intake first.",
        ));
    };
    normalize_repo_slug(raw).map_err(ModuleError::invalid_input)
}

impl IssueSourceProvider for GitHubSource {
    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::from_static(SOURCE_ID), "GitHub", "GH")
            .with_work_kinds([WorkKind::Issue, WorkKind::PullRequest])
            .with_description("Issues and pull requests from one repository")
            .with_trusted_authors("members and collaborators")
    }

    fn filter_qualifiers(&self, kind: WorkKind) -> Vec<IssueFilterQualifier> {
        filter_qualifiers(kind)
    }

    fn settings_schema(
        &self,
        _ctx: &ModuleContext,
        project: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        let mut repository = Field::new(
            settings::REPOSITORY,
            "Repository",
            FieldKind::Text {
                placeholder: Some("owner/repo".to_owned()),
                multiline: false,
            },
        )
        .with_description("The repository whose issues and pull requests become work.")
        .with_required(true);
        if let Some(detected) = project.git_remote_url.as_deref().and_then(parse_repo_slug) {
            repository = repository.with_default(serde_json::Value::String(detected));
        }
        let sign_in = Field::new(
            settings::SIGN_IN,
            "Sign in with",
            FieldKind::choice([
                SelectChoice::new(settings::SIGN_IN_GH_CLI, "GitHub CLI (gh)")
                    .with_description("Your own `gh auth login`"),
                SelectChoice::new(settings::SIGN_IN_TOKEN, "Personal access token")
                    .with_description("One of the GitHub tokens in Settings › Secrets"),
            ]),
        )
        .with_default(serde_json::Value::String(
            settings::SIGN_IN_GH_CLI.to_owned(),
        ));
        let token = Field::new(
            settings::TOKEN,
            "Token",
            FieldKind::SecretPicker {
                placeholder: Some("Choose a GitHub token".to_owned()),
            },
        )
        .with_description("Grant read access to Issues, Pull requests or both for sync. Grant write access for comments, labels and status changes.")
        .with_required(true)
        .with_visible_when(FieldCondition::equals(
            settings::SIGN_IN,
            settings::SIGN_IN_TOKEN,
        ));
        let completed_days = Field::new(
            settings::COMPLETED_DAYS,
            "Days of completed work",
            FieldKind::integer(Some(0), Some(i64::from(MAX_COMPLETED_DAYS))),
        )
        .with_description("How many days back to look for closed issues and pull requests. Set to 0 to check only known items for closure.")
        .with_default(serde_json::Value::from(DEFAULT_COMPLETED_DAYS));
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("repository", "GitHub")
                .with_item(repository)
                .with_item(sign_in)
                .with_item(token)
                .with_item(completed_days),
        ))
    }

    fn validate_settings(
        &self,
        _ctx: &ModuleContext,
        project: &IssueProject,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        Ok(match project.text_setting(settings::REPOSITORY) {
            Some(raw) if normalize_repo_slug(raw).is_err() => vec![FieldProblem::new(
                settings::REPOSITORY,
                "has to be owner/repo, or the repository's github.com address",
            )],
            _ => Vec::new(),
        })
    }

    fn list_issues(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        list_work(ctx, project, WorkKind::Issue, filters, cancel)
    }

    fn list_pull_requests(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        list_work(ctx, project, WorkKind::PullRequest, filters, cancel)
    }

    fn tracker_states(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
        kind: WorkKind,
        cancel: &CancelToken,
    ) -> Result<Vec<TrackerState>, ModuleError> {
        if cancel.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        let open = TrackerState::new("open", "Open", false);
        Ok(match kind {
            WorkKind::Issue => vec![
                open,
                TrackerState::new("completed", "Completed", true),
                TrackerState::new("not_planned", "Not planned", true),
            ],
            WorkKind::PullRequest => vec![
                open,
                TrackerState::new("merged", "Merged", true),
                TrackerState::new("closed", "Closed", true),
            ],
        })
    }

    fn lookup_work(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        cancel: &CancelToken,
    ) -> Result<Option<Issue>, ModuleError> {
        if cancel.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        let repo = repo_of(project)?;
        let endpoint = format!("repos/{repo}/{}/{}", resource(target.kind), target.number);
        // GitHub can hide inaccessible items behind a 404. Propagate it as an error.
        let body = Connection::open(ctx, project)?.get(ctx, &endpoint, &[], cancel)?;
        parse_work(&repo, target, &body).map(Some)
    }

    fn comment_on_issue(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        body: &str,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        let issue = target.number;
        let repo = repo_of(project)?;
        Connection::open(ctx, project)?.comment(ctx, &repo, issue, body, cancel)?;
        ctx.log().log(
            LogLevel::Info,
            "issues",
            &format!(
                "github.comment.posted repo={repo} kind={} number={issue} chars={}",
                target.kind.as_str(),
                body.chars().count()
            ),
        );
        Ok(())
    }

    fn update_labels(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        add: &[String],
        remove: &[String],
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        let issue = target.number;
        let repo = repo_of(project)?;
        let connection = Connection::open(ctx, project)?;
        let mut failures = Vec::new();
        for label in add
            .iter()
            .map(|label| label.trim())
            .filter(|l| !l.is_empty())
        {
            if let Err(err) = connection.add_label(ctx, &repo, issue, label, cancel) {
                if err.is_cancelled() {
                    return Err(err);
                }
                failures.push(format!("couldn't add '{label}': {err}"));
            }
        }
        for label in remove
            .iter()
            .map(|label| label.trim())
            .filter(|l| !l.is_empty())
        {
            if let Err(err) = connection.remove_label(ctx, &repo, issue, label, cancel) {
                if err.is_cancelled() {
                    return Err(err);
                }
                failures.push(format!("couldn't remove '{label}': {err}"));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(ModuleError::other(failures.join("; ")))
        }
    }

    fn set_status(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        status: &str,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        if target.kind == WorkKind::PullRequest {
            let open = match status.trim().to_ascii_lowercase().as_str() {
                "open" => true,
                "closed" => false,
                _ => {
                    return Err(ModuleError::invalid_input(
                        "GitHub pull requests can be `open` or `closed`.",
                    ));
                }
            };
            let repo = repo_of(project)?;
            return Connection::open(ctx, project)?.set_pull_request_open(
                ctx,
                &repo,
                target.number,
                open,
                cancel,
            );
        }
        let Some(parsed) = Status::parse(status) else {
            return Err(ModuleError::invalid_input(format!(
                "GitHub issues can be {}, not `{}`",
                Status::NAMES,
                status.trim()
            )));
        };
        let repo = repo_of(project)?;
        Connection::open(ctx, project)?.set_status(ctx, &repo, target.number, parsed, cancel)
    }
}

fn list_work(
    ctx: &ModuleContext,
    project: &IssueProject,
    kind: WorkKind,
    filters: &[IssueFilterClause],
    cancel: &CancelToken,
) -> Result<IssueList, ModuleError> {
    let repo = repo_of(project)?;
    let connection = Connection::open(ctx, project)?;
    let query = search_query(filters);
    let server_filtered = !query.is_empty();
    let days = project
        .settings
        .get(settings::COMPLETED_DAYS)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(u64::from(DEFAULT_COMPLETED_DAYS));
    let fetch = |cutoff| {
        if server_filtered {
            search_work(ctx, &connection, &repo, kind, &query, cutoff, cancel)
        } else {
            list_pages(ctx, &connection, &repo, kind, cutoff, cancel)
        }
    };
    let (mut issues, mut complete) = fetch(None).inspect_err(|_| {
        ctx.log().log(
            LogLevel::Warn,
            "issues",
            &format!("github.issues.fetch_failed repo={repo} kind={kind:?}"),
        );
    })?;
    // A closure can race pagination. Keep one record per number, preferring
    // the open list over possibly stale search hits.
    issues.retain(|item| item.state == "OPEN" && !item.is_completed());
    if days > 0 {
        let cutoff = Utc::now() - Duration::days(days.min(u64::from(MAX_COMPLETED_DAYS)) as i64);
        let (closed, all_read) = fetch(Some(cutoff))?;
        complete &= all_read;
        let open: std::collections::BTreeSet<_> = issues.iter().map(|item| item.number).collect();
        for item in closed {
            if item.state != "CLOSED" || open.contains(&item.number) {
                continue;
            }
            let at = item
                .completed_at
                .as_deref()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .ok_or_else(|| {
                    ModuleError::other(format!(
                        "Missing or invalid GitHub closure time for {repo}#{}",
                        item.number
                    ))
                })?;
            if at >= cutoff {
                issues.push(item);
            }
        }
    }
    ctx.log().log(
        LogLevel::Info,
        "issues",
        &format!(
            "github.issues.fetched repo={repo} kind={kind:?} count={} complete={complete} server_filtered={server_filtered}",
            issues.len()
        ),
    );
    Ok(IssueList::new(repo, issues)
        .with_server_filtered(server_filtered)
        .with_complete(complete))
}

fn resource(kind: WorkKind) -> &'static str {
    match kind {
        WorkKind::Issue => "issues",
        WorkKind::PullRequest => "pulls",
    }
}

/// Keep the oldest-first open list independent of the recent closures. The
/// pulls endpoint has no closure filter, so walk backwards by last update.
fn list_pages(
    ctx: &ModuleContext,
    connection: &Connection,
    repo: &str,
    kind: WorkKind,
    cutoff: Option<DateTime<Utc>>,
    cancel: &CancelToken,
) -> Result<(Vec<Issue>, bool), ModuleError> {
    let endpoint = format!("repos/{repo}/{}", resource(kind));
    let (state, sort, direction) = if cutoff.is_some() {
        ("closed", "updated", "desc")
    } else {
        ("open", "created", "asc")
    };
    let mut pages = IssuePages::default();
    for page in 1..=MAX_SYNCED_ISSUES / ISSUES_PER_PAGE {
        let body = connection.get(
            ctx,
            &endpoint,
            &[
                ("state", state.to_owned()),
                ("sort", sort.to_owned()),
                ("direction", direction.to_owned()),
                ("per_page", ISSUES_PER_PAGE.to_string()),
                ("page", page.to_string()),
            ],
            cancel,
        )?;
        let (count, items) = match kind {
            WorkKind::Issue => parse_issue_page(repo, &body),
            WorkKind::PullRequest => parse_pull_request_page(repo, &body),
        }
        .map_err(ModuleError::other)?;
        let past_window = cutoff.is_some_and(|since| {
            items.iter().any(|item| {
                item.updated_at
                    .as_deref()
                    .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                    .is_some_and(|at| at < since)
            })
        });
        pages.extend(items);
        if count < ISSUES_PER_PAGE || past_window {
            return Ok((pages.issues, true));
        }
    }
    // Every page was full, so more issues may follow the last one read.
    Ok((pages.issues, false))
}

/// Searches `repo`'s work for `query`. The result is complete when every match GitHub
/// counted was read and no page says the search gave up early.
fn search_work(
    ctx: &ModuleContext,
    connection: &Connection,
    repo: &str,
    kind: WorkKind,
    query: &str,
    cutoff: Option<DateTime<Utc>>,
    cancel: &CancelToken,
) -> Result<(Vec<Issue>, bool), ModuleError> {
    let resource = match kind {
        WorkKind::Issue => "issue",
        WorkKind::PullRequest => "pr",
    };
    let (state, sort, order) = match cutoff {
        Some(since) => (
            format!(
                "is:closed closed:>={}",
                since.to_rfc3339_opts(SecondsFormat::Secs, true)
            ),
            "updated",
            "desc",
        ),
        None => ("is:open".to_owned(), "created", "asc"),
    };
    let q = format!("repo:{repo} is:{resource} {state} {query}");
    let mut pages = IssuePages::default();
    let mut read = 0u64;
    let mut gave_up = false;
    for page in 1..=MAX_SYNCED_ISSUES / ISSUES_PER_PAGE {
        let body = connection.get(
            ctx,
            "search/issues",
            &[
                ("q", q.clone()),
                ("sort", sort.to_owned()),
                ("order", order.to_owned()),
                ("per_page", ISSUES_PER_PAGE.to_string()),
                ("page", page.to_string()),
            ],
            cancel,
        )?;
        let results = parse_search_page(&body).map_err(ModuleError::other)?;
        gave_up |= results.incomplete_results;
        read += results.items.len() as u64;
        let last_page = results.items.len() < ISSUES_PER_PAGE || read >= results.total_count;
        let total = results.total_count;
        match kind {
            WorkKind::Issue => pages.add(repo, results.items),
            WorkKind::PullRequest => pages.add_pull_requests(repo, results.items, |number| {
                connection.get(ctx, &format!("repos/{repo}/pulls/{number}"), &[], cancel)
            })?,
        }
        if last_page {
            return Ok((pages.issues, !gave_up && read >= total));
        }
    }
    // GitHub's search returns no more than the pages read, so any further matches went unread.
    Ok((pages.issues, false))
}
