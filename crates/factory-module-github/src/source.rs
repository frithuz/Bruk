//! The GitHub Issues source.

use factory_module_api::{
    CancelToken, IssueSourceId, ModuleContext, ModuleError,
    issues::{
        IssueFilterClause, IssueFilterQualifier, IssueList, IssueProject, IssueSourceDescriptor,
        IssueSourceProvider, WorkKind, WorkTarget,
    },
    services::LogLevel,
    settings::{
        Field, FieldCondition, FieldKind, FieldProblem, SelectChoice, SettingsSchema,
        SettingsSection,
    },
};

use crate::{
    MAX_SYNCED_ISSUES, SOURCE_ID,
    connection::{Connection, Status},
    parse::{IssuePages, parse_issue_page, parse_pull_request_page, parse_search_page},
    qualifiers::{filter_qualifiers, search_query},
    repo::{normalize_repo_slug, parse_repo_slug},
    settings,
};

/// Issues read per page.
const ISSUES_PER_PAGE: usize = 100;

/// GitHub Issues: one repository's open issues.
pub struct GitHubIssues {
    _private: (),
}

impl GitHubIssues {
    pub fn new() -> Self {
        Self { _private: () }
    }
}

impl Default for GitHubIssues {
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

impl IssueSourceProvider for GitHubIssues {
    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::from_static(SOURCE_ID), "GitHub Issues", "GH")
            .with_description("Issues and labels from one repository")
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
        .with_description("The repository whose open issues become work.")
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
        .with_description("Needs read and write access to the repository's issues.")
        .with_required(true)
        .with_visible_when(FieldCondition::equals(
            settings::SIGN_IN,
            settings::SIGN_IN_TOKEN,
        ));
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("repository", "GitHub")
                .with_item(repository)
                .with_item(sign_in)
                .with_item(token),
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

    fn comment_on_issue(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        target: WorkTarget,
        body: &str,
        cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        let issue = target.issue_number()?;
        let repo = repo_of(project)?;
        Connection::open(ctx, project)?.comment(ctx, &repo, issue, body, cancel)?;
        ctx.log().log(
            LogLevel::Info,
            "issues",
            &format!(
                "github.comment.posted repo={repo} issue=#{issue} chars={}",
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
        let issue = target.issue_number()?;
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
        let issue = target.issue_number()?;
        let Some(parsed) = Status::parse(status) else {
            return Err(ModuleError::invalid_input(format!(
                "GitHub issues can be {}, not `{}`",
                Status::NAMES,
                status.trim()
            )));
        };
        let repo = repo_of(project)?;
        Connection::open(ctx, project)?.set_status(ctx, &repo, issue, parsed, cancel)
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
    let fetched = if server_filtered {
        search_open_work(ctx, &connection, &repo, kind, &query, cancel)
    } else {
        list_open_work(ctx, &connection, &repo, kind, cancel)
    };
    let (issues, complete) = fetched.inspect_err(|err| {
        ctx.log().log(
            LogLevel::Warn,
            "issues",
            &format!("github.issues.fetch_failed repo={repo} kind={kind:?} err={err}"),
        );
    })?;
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

/// Lists open work oldest first, so items opened while the pages are read land
/// after them. The list is complete when a page comes back short.
fn list_open_work(
    ctx: &ModuleContext,
    connection: &Connection,
    repo: &str,
    kind: WorkKind,
    cancel: &CancelToken,
) -> Result<(Vec<factory_module_api::issues::Issue>, bool), ModuleError> {
    let resource = match kind {
        WorkKind::Issue => "issues",
        WorkKind::PullRequest => "pulls",
    };
    let endpoint = format!("repos/{repo}/{resource}");
    let mut pages = IssuePages::default();
    for page in 1..=MAX_SYNCED_ISSUES / ISSUES_PER_PAGE {
        let body = connection.get(
            ctx,
            &endpoint,
            &[
                ("state", "open".to_owned()),
                ("sort", "created".to_owned()),
                ("direction", "asc".to_owned()),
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
        pages.extend(items);
        if count < ISSUES_PER_PAGE {
            return Ok((pages.issues, true));
        }
    }
    // Every page was full, so more issues may follow the last one read.
    Ok((pages.issues, false))
}

/// Searches `repo`'s open work for `query`. The result is complete when every match GitHub
/// counted was read and no page says the search gave up early.
fn search_open_work(
    ctx: &ModuleContext,
    connection: &Connection,
    repo: &str,
    kind: WorkKind,
    query: &str,
    cancel: &CancelToken,
) -> Result<(Vec<factory_module_api::issues::Issue>, bool), ModuleError> {
    let resource = match kind {
        WorkKind::Issue => "issue",
        WorkKind::PullRequest => "pr",
    };
    let q = format!("repo:{repo} is:{resource} is:open {query}");
    let mut pages = IssuePages::default();
    let mut read = 0u64;
    let mut gave_up = false;
    for page in 1..=MAX_SYNCED_ISSUES / ISSUES_PER_PAGE {
        let body = connection.get(
            ctx,
            "search/issues",
            &[
                ("q", q.clone()),
                ("sort", "created".to_owned()),
                ("order", "asc".to_owned()),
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
