//! The GitHub module against the test host: `gh` answered by the fake process service, the REST
//! API by the fake HTTP service.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use factory_module_api::{
    CancelToken, Module, ModuleContext, ModuleError,
    issues::{
        IssueFilterClause, IssueList, IssueProject, IssueSourceProvider, PullRequest, WorkKind,
        WorkTarget, standard,
    },
    services::{HttpMethod, ProcessOutput, ProcessSpec},
    settings::SettingsMap,
    testing::{HttpFixture, TestHost},
};
use serde_json::json;
use tempfile::TempDir;

use crate::{
    GitHubModule, MAX_SYNCED_ISSUES, normalize_repo_slug, parse_repo_slug, search_query, settings,
};

const ISSUES_PER_PAGE: usize = 100;

struct Fixture {
    _temp: TempDir,
    host: TestHost,
    module: GitHubModule,
    gh: PathBuf,
    /// `gh api` answers by endpoint and page.
    pages: Arc<Mutex<Vec<(String, usize, String)>>>,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let module = GitHubModule::new();
        let host = TestHost::for_module(&module, temp.path().join("home"));
        let bin = temp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let gh = bin.join("gh");
        std::fs::write(&gh, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        host.process()
            .set_login_shell_path([PathBuf::from("/nowhere"), bin.clone()]);
        let pages: Arc<Mutex<Vec<(String, usize, String)>>> = Arc::default();
        let answers = pages.clone();
        host.process().respond_with(move |spec: &ProcessSpec| {
            if spec.args.first().map(String::as_str) != Some("api") {
                return Some(Ok(ProcessOutput::ok("")));
            }
            let endpoint = spec.args.get(3).cloned().unwrap_or_default();
            let endpoint = if spec
                .args
                .iter()
                .any(|arg| arg == "state=closed" || arg.contains(" is:closed "))
            {
                format!("{endpoint}:closed")
            } else {
                endpoint
            };
            let page = spec
                .args
                .iter()
                .find_map(|arg| arg.strip_prefix("page="))
                .and_then(|page| page.parse().ok())
                .unwrap_or(1);
            let answers = answers.lock().unwrap();
            let body = answers
                .iter()
                .rev()
                .find(|(e, p, _)| *e == endpoint && *p == page)
                .map(|(_, _, body)| body.clone())
                .unwrap_or_else(|| {
                    if endpoint.starts_with("search/issues") {
                        json!({"total_count": 0, "items": []}).to_string()
                    } else {
                        "[]".to_owned()
                    }
                });
            Some(Ok(ProcessOutput::ok(body)))
        });
        Self {
            _temp: temp,
            host,
            module,
            gh,
            pages,
        }
    }

    fn page(&self, endpoint: &str, page: usize, body: serde_json::Value) {
        self.pages
            .lock()
            .unwrap()
            .push((endpoint.to_owned(), page, body.to_string()));
    }

    fn source(&self) -> Arc<dyn IssueSourceProvider> {
        self.host
            .issue_sources(&self.module)
            .unwrap()
            .into_iter()
            .next()
            .unwrap()
    }

    fn ctx(&self) -> ModuleContext {
        self.host.context()
    }

    fn list(
        &self,
        project: &IssueProject,
        filters: &[IssueFilterClause],
    ) -> Result<IssueList, ModuleError> {
        self.source()
            .list_issues(&self.ctx(), project, filters, &CancelToken::new())
    }

    fn gh_args(&self) -> Vec<String> {
        self.host
            .process()
            .specs()
            .into_iter()
            .map(|spec| spec.args.join(" "))
            .collect()
    }
}

fn project(values: serde_json::Value) -> IssueProject {
    let settings: SettingsMap = serde_json::from_value(values).unwrap();
    IssueProject::new(4, "api", "/src/api").with_settings(settings)
}

fn cli_project() -> IssueProject {
    project(json!({ "repository": "acme/api", "sign_in": "gh_cli" }))
}

fn token_project() -> IssueProject {
    project(json!({ "repository": "acme/api", "sign_in": "personal_token", "token": "secret-7" }))
}

fn rest_issue(number: u32) -> serde_json::Value {
    json!({
        "number": number,
        "title": format!("Issue {number}"),
        "html_url": format!("https://github.com/acme/api/issues/{number}"),
        "repository_url": "https://api.github.com/repos/acme/api",
        "state": "open",
        "author_association": "MEMBER",
    })
}

fn rest_issues(numbers: impl IntoIterator<Item = u32>) -> serde_json::Value {
    serde_json::Value::Array(numbers.into_iter().map(rest_issue).collect())
}

#[test]
fn the_module_loads_with_its_issue_source() {
    let f = Fixture::new();
    f.host.load(&f.module).unwrap();
    let manifest = f.module.manifest();
    assert_eq!(manifest.contributions.issue_sources, ["github"]);
    let descriptor = f.source().descriptor();
    assert_eq!(descriptor.id, "github");
    assert_eq!(descriptor.name, "GitHub");
    assert_eq!(descriptor.badge, "GH");
    assert_eq!(
        descriptor.trusted_authors_phrase(),
        "members and collaborators"
    );
    assert_eq!(
        descriptor.trusted_authors_note(),
        None,
        "Bruk's own line says the rest"
    );
    let qualifiers = f
        .source()
        .filter_qualifiers(factory_module_api::issues::WorkKind::Issue);
    assert_eq!(qualifiers.len(), 18);
    assert_eq!(qualifiers[0].id, standard::LABEL);
    assert!(
        qualifiers
            .iter()
            .any(|q| q.id == "involves" && !q.is_standard())
    );
}

#[test]
fn normalizes_repo_slugs_and_github_urls() {
    for raw in [
        "acme/api-gateway",
        "https://github.com/acme/api-gateway.git",
        "git@github.com:acme/api-gateway.git",
        "ssh://git@github.com/acme/api-gateway/",
    ] {
        assert_eq!(
            normalize_repo_slug(raw).unwrap(),
            "acme/api-gateway",
            "{raw}"
        );
    }
    assert!(normalize_repo_slug("").is_err());
    assert!(normalize_repo_slug("just-a-repo").is_err());
    assert_eq!(
        normalize_repo_slug("acme/repo/extra").unwrap_err(),
        "GitHub repository must be in 'owner/repo' format (got 'acme/repo/extra')."
    );
    assert!(parse_repo_slug("git@gitlab.com:acme/repo.git").is_none());
}

#[test]
fn the_settings_start_from_the_projects_github_remote() {
    let f = Fixture::new();
    let source = f.source();
    let fresh =
        IssueProject::new(4, "api", "/src/api").with_git_remote_url("git@github.com:acme/api.git");
    let schema = source.settings_schema(&f.ctx(), &fresh).unwrap();
    schema.validate().unwrap();
    let defaults = schema.defaults();
    assert_eq!(defaults["repository"], "acme/api");
    assert_eq!(defaults["sign_in"], "gh_cli");
    assert_eq!(defaults["completed_days"], 7);
    for invalid in [-1, 91] {
        let mut values = defaults.clone();
        values.insert("completed_days".to_owned(), json!(invalid));
        assert_eq!(schema.check_values(&values)[0].field, "completed_days");
    }

    // The token is asked for only with a token sign-in, and then it's needed.
    let token = schema
        .items()
        .find(|item| item.id() == settings::TOKEN)
        .unwrap();
    assert!(!factory_module_api::settings::SettingsSchema::is_visible(
        token,
        &schema.resolve(&SettingsMap::new())
    ));
    let mut picked = SettingsMap::new();
    picked.insert("sign_in".to_owned(), json!("personal_token"));
    let problems = schema.check_values(&picked);
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].field, "token");

    let elsewhere =
        IssueProject::new(4, "api", "/src/api").with_git_remote_url("git@gitlab.com:acme/api.git");
    assert!(
        !source
            .settings_schema(&f.ctx(), &elsewhere)
            .unwrap()
            .defaults()
            .contains_key("repository")
    );

    let problems = source
        .validate_settings(&f.ctx(), &project(json!({ "repository": "not a repo" })))
        .unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].field, "repository");
    assert!(
        source
            .validate_settings(&f.ctx(), &cli_project())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn parses_issues_with_assignees_author_milestone_comments_and_trust() {
    let f = Fixture::new();
    f.page(
        "repos/acme/api/issues",
        1,
        json!([
            {
                "number": 42,
                "title": "Fix timeout on retry",
                "body": "Retries do not apply jitter.",
                "labels": [{"id": 1, "name": "agent-ready"}, {"id": 2, "name": "bug"}],
                "assignees": [{"login": "octocat"}, {"login": "alice"}],
                "user": {"login": "bob", "type": "User"},
                "milestone": {"number": 3, "title": "v2.0"},
                "comments": 3,
                "created_at": "2026-11-20T09:00:00Z",
                "updated_at": "2026-11-22T12:00:00Z",
                "html_url": "https://github.com/acme/api/issues/42",
                "repository_url": "https://api.github.com/repos/acme/api",
                "state": "open",
                "author_association": "COLLABORATOR"
            },
            {
                "number": 43,
                "title": "Update README",
                "body": null,
                "labels": [],
                "assignees": null,
                "user": null,
                "milestone": null,
                "comments": 0,
                "html_url": "",
                "state": "open",
                "author_association": "CONTRIBUTOR"
            },
            {
                "number": 44,
                "title": "Bump deps",
                "user": {"login": "dependabot[bot]"},
                "pull_request": {"url": "https://api.github.com/repos/acme/api/pulls/44"},
                "state": "open"
            },
            {
                "number": 7,
                "title": "Someone else's issue",
                "repository_url": "https://api.github.com/repos/other/api",
                "state": "open"
            }
        ]),
    );
    let list = f.list(&cli_project(), &[]).unwrap();
    assert_eq!(list.source_label, "acme/api");
    assert!(list.complete);
    assert!(!list.server_filtered);
    let issues = list.issues;
    assert_eq!(
        issues.iter().map(|i| i.number).collect::<Vec<_>>(),
        [42, 43],
        "pull requests and other repositories' issues are left out"
    );
    assert_eq!(issues[0].labels, ["agent-ready", "bug"]);
    assert_eq!(issues[0].assignees, ["octocat", "alice"]);
    assert_eq!(issues[0].author.as_deref(), Some("bob"));
    assert_eq!(issues[0].milestone.as_deref(), Some("v2.0"));
    assert_eq!(issues[0].comments_count, 3);
    assert_eq!(
        issues[0].created_at.as_deref(),
        Some("2026-11-20T09:00:00Z")
    );
    assert_eq!(issues[0].state, "OPEN");
    assert!(issues[0].author_trusted);
    assert!(issues[1].assignees.is_empty());
    assert_eq!(issues[1].author, None);
    assert_eq!(issues[1].body, "");
    assert_eq!(issues[1].url, "https://github.com/acme/api/issues/43");
    assert!(!issues[1].author_trusted);
}

#[test]
fn only_owners_members_and_collaborators_are_trusted() {
    let f = Fixture::new();
    let associations = [
        ("OWNER", true),
        ("MEMBER", true),
        ("COLLABORATOR", true),
        ("collaborator", true),
        ("CONTRIBUTOR", false),
        ("FIRST_TIME_CONTRIBUTOR", false),
        ("MANNEQUIN", false),
        ("NONE", false),
        ("", false),
    ];
    let page: Vec<serde_json::Value> = associations
        .iter()
        .enumerate()
        .map(|(i, (association, _))| {
            let mut issue = rest_issue(i as u32 + 1);
            issue["author_association"] = json!(association);
            issue
        })
        .collect();
    f.page("repos/acme/api/issues", 1, serde_json::Value::Array(page));
    let issues = f.list(&cli_project(), &[]).unwrap().issues;
    for (issue, (association, trusted)) in issues.iter().zip(associations) {
        assert_eq!(issue.author_trusted, trusted, "{association}");
    }
}

#[test]
fn lists_every_page_of_open_issues_and_stops_at_the_limit() {
    let f = Fixture::new();
    f.page("repos/acme/api/issues", 1, rest_issues(1..=100));
    f.page("repos/acme/api/issues", 2, rest_issues(101..=103));
    let list = f.list(&cli_project(), &[]).unwrap();
    assert_eq!(list.issues.len(), 103);
    assert!(list.complete);
    assert_eq!(
        f.gh_args()[0],
        "api --method GET repos/acme/api/issues -f state=open -f sort=created -f direction=asc -f per_page=100 -f page=1"
    );

    for page in 1..=MAX_SYNCED_ISSUES / ISSUES_PER_PAGE {
        let first = ((page - 1) * ISSUES_PER_PAGE) as u32 + 1;
        f.page(
            "repos/acme/api/issues",
            page,
            rest_issues(first..first + ISSUES_PER_PAGE as u32),
        );
    }
    let capped = f.list(&cli_project(), &[]).unwrap();
    assert_eq!(capped.issues.len(), MAX_SYNCED_ISSUES);
    assert!(!capped.complete, "every page was full, so more may follow");
}

fn rest_pull(number: u32) -> serde_json::Value {
    json!({
        "number": number,
        "state": "open",
        "user": {"login": "sam"},
        "author_association": "MEMBER",
        "draft": true,
        "head": {"ref": "docs/readme", "sha": "0123456789abcdef0123456789abcdef01234567", "repo": {"full_name": "sam/api"}},
        "base": {"ref": "main", "repo": {"full_name": "acme/api"}}
    })
}

#[test]
fn lists_fork_pull_requests_with_trust_from_the_author_alone() {
    let f = Fixture::new();
    f.host.secrets().insert_picked("secret-7", "ghp_test_0123");
    let mut member = rest_pull(7);
    member["comments"] = json!([{"user": {"login": "guest"}, "author_association": "NONE"}]);
    let mut outside = rest_pull(8);
    outside["user"] = json!({"login": "guest"});
    outside["head"]["repo"]["full_name"] = json!("guest/api");
    outside["author_association"] = json!("CONTRIBUTOR");
    outside["comments"] = json!([
        {"user": {"login": "guest"}, "author_association": "NONE"},
        {"user": {"login": "maintainer"}, "author_association": "OWNER"}
    ]);
    f.host.http().respond(
        api("repos/acme/api/pulls?state=open&sort=created&direction=asc&per_page=100&page=1"),
        HttpFixture::json(&json!([member, outside])),
    );
    f.host.http().respond(
        api("repos/acme/api/pulls?state=closed&sort=updated&direction=desc&per_page=100&page=1"),
        HttpFixture::json(&json!([])),
    );
    let list = f
        .source()
        .list_pull_requests(&f.ctx(), &token_project(), &[], &CancelToken::new())
        .unwrap();
    assert_eq!(list.source_label, "acme/api");
    assert!(list.complete);
    assert!(!list.server_filtered);
    assert_eq!(list.issues.len(), 2);
    assert!(list.issues[0].author_trusted);
    let pull = &list.issues[1];
    assert_eq!(pull.author.as_deref(), Some("guest"));
    assert!(!pull.author_trusted);
    assert_eq!(pull.comments_count, 2);
    assert_eq!(
        pull.pull_request,
        Some(PullRequest::new(
            "docs/readme",
            "main",
            "0123456789abcdef0123456789abcdef01234567",
            true,
            "refs/pull/8/head"
        ))
    );
}

#[test]
fn lists_open_pulls_oldest_first_and_marks_the_limit_incomplete() {
    let f = Fixture::new();
    let endpoint = "repos/acme/api/pulls";
    let list = || {
        f.source()
            .list_pull_requests(&f.ctx(), &cli_project(), &[], &CancelToken::new())
            .unwrap()
    };
    let mut first: Vec<_> = (1..=100).map(rest_pull).collect();
    first[0] = rest_pull(factory_module_api::issues::ISSUE_NUMBER_LIMIT);
    f.page(endpoint, 1, json!(first));
    f.page(endpoint, 2, json!([rest_pull(100), rest_pull(101)]));
    let pulls = list();
    assert!(pulls.complete);
    assert_eq!(
        pulls
            .issues
            .iter()
            .map(|pull| pull.number)
            .collect::<Vec<_>>(),
        (2..=101).collect::<Vec<_>>()
    );
    assert_eq!(
        f.gh_args()[0],
        "api --method GET repos/acme/api/pulls -f state=open -f sort=created -f direction=asc -f per_page=100 -f page=1"
    );

    for page in 1..=MAX_SYNCED_ISSUES / ISSUES_PER_PAGE {
        let first = ((page - 1) * ISSUES_PER_PAGE) as u32 + 1;
        let items = (first..first + ISSUES_PER_PAGE as u32)
            .map(rest_pull)
            .collect();
        f.page(endpoint, page, serde_json::Value::Array(items));
    }
    let capped = list();
    assert_eq!(capped.issues.len(), MAX_SYNCED_ISSUES);
    assert!(!capped.complete);
}

#[test]
fn builds_github_search_queries() {
    let clauses = vec![
        IssueFilterClause::label("good first issue"),
        IssueFilterClause::standard(standard::ASSIGNEE, "@octocat", false),
        IssueFilterClause::standard(standard::LABEL, "blocked", true),
        IssueFilterClause::standard(standard::MILESTONE, "v2.0", false),
        IssueFilterClause::standard(standard::COMMENTS, ">=2", false),
        IssueFilterClause::standard(standard::CREATED, ">2026-11-01", false),
        IssueFilterClause::standard(standard::IN_TITLE, "time out", true),
        IssueFilterClause::raw("issue_type", "Bug", false),
        IssueFilterClause::raw("involves", "alice", true),
        IssueFilterClause::standard(standard::MISSING, "milestone", false),
        IssueFilterClause::standard(standard::QUERY, "reactions:>3", false),
        IssueFilterClause::standard(standard::ASSIGNEE, "@me", false),
    ];
    assert_eq!(
        search_query(&clauses),
        r#"label:"good first issue" assignee:octocat -label:blocked milestone:v2.0 comments:>=2 created:>2026-11-01 -"time out" in:title type:Bug -involves:alice no:milestone reactions:>3 assignee:@me"#
    );
    assert_eq!(search_query(&[]), "");
}

#[test]
fn sends_every_intake_filter_to_github_search() {
    let f = Fixture::new();
    let mut items = rest_issues([5, 9]);
    items.as_array_mut().unwrap().push(json!({
        "number": 3,
        "title": "Another repository's issue",
        "repository_url": "https://api.github.com/repos/other/api",
        "state": "open",
    }));
    f.page(
        "search/issues",
        1,
        json!({"total_count": 3, "incomplete_results": false, "items": items}),
    );
    let filters = [
        IssueFilterClause::label("agent ready"),
        IssueFilterClause::standard(standard::ASSIGNEE, "octocat", false),
    ];
    let list = f.list(&cli_project(), &filters).unwrap();
    assert!(list.server_filtered);
    assert!(list.complete);
    assert_eq!(
        list.issues.iter().map(|i| i.number).collect::<Vec<_>>(),
        [5, 9]
    );
    assert_eq!(
        f.gh_args()[0],
        r#"api --method GET search/issues -f q=repo:acme/api is:issue is:open label:"agent ready" assignee:octocat -f sort=created -f order=asc -f per_page=100 -f page=1"#
    );

    // A search GitHub cut short is incomplete, even when every page it gave was read.
    f.page(
        "search/issues",
        1,
        json!({"total_count": 2, "incomplete_results": true, "items": rest_issues([5, 9])}),
    );
    assert!(!f.list(&cli_project(), &filters).unwrap().complete);
}

#[test]
fn the_cli_sign_in_runs_the_users_gh_without_prompts_or_debug_output() {
    let f = Fixture::new();
    f.list(&cli_project(), &[]).unwrap();
    let spec = f.host.process().specs().remove(0);
    assert_eq!(spec.program, f.gh);
    assert_eq!(
        spec.env.get("GH_PROMPT_DISABLED").map(String::as_str),
        Some("1")
    );
    assert!(spec.removes_var("GH_DEBUG"));
    assert!(spec.removes_var("DEBUG"));
    assert_eq!(spec.timeout_secs, Some(60));
    assert!(f.host.http().requests().is_empty());
}

#[test]
fn says_when_gh_is_missing_or_not_signed_in() {
    let f = Fixture::new();
    f.host.process().set_login_shell_path(Vec::<PathBuf>::new());
    let err = f.list(&cli_project(), &[]).unwrap_err();
    assert!(
        err.to_string()
            .starts_with("GitHub CLI ('gh') was not found on PATH."),
        "{err}"
    );

    let f = Fixture::new();
    f.host.process().stub_any_args(
        f.gh.to_str().unwrap(),
        ProcessOutput::failed(
            1,
            "HTTP 401: Bad credentials (https://api.github.com/graphql)\n",
        ),
    );
    let err = f.list(&cli_project(), &[]).unwrap_err();
    assert_eq!(
        err.to_string(),
        "GitHub authentication failed: HTTP 401: Bad credentials (https://api.github.com/graphql)"
    );

    f.host.process().stub_any_args(
        f.gh.to_str().unwrap(),
        ProcessOutput::failed(1, "Not Found\n"),
    );
    assert_eq!(
        f.list(&cli_project(), &[]).unwrap_err().to_string(),
        "GitHub CLI command `gh api repos/acme/api/issues` failed: Not Found"
    );
}

#[test]
fn a_project_without_a_valid_repository_is_refused_before_reaching_github() {
    let f = Fixture::new();
    let err = f.list(&project(json!({})), &[]).unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }), "{err:?}");
    let err = f
        .list(&project(json!({ "repository": "acme" })), &[])
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "GitHub repository must be in 'owner/repo' format (got 'acme')."
    );
    assert!(f.host.process().specs().is_empty());
}

#[test]
fn writes_comments_labels_and_status_back_with_gh() {
    let f = Fixture::new();
    let source = f.source();
    let ctx = f.ctx();
    let cancel = CancelToken::new();
    source
        .comment_on_issue(
            &ctx,
            &cli_project(),
            WorkTarget::issue(7),
            "Run #3 finished.",
            &cancel,
        )
        .unwrap();
    source
        .update_labels(
            &ctx,
            &cli_project(),
            WorkTarget::issue(7),
            &["agent-working".to_owned()],
            &["agent-ready".to_owned(), " ".to_owned()],
            &cancel,
        )
        .unwrap();
    source
        .set_status(
            &ctx,
            &cli_project(),
            WorkTarget::issue(7),
            "closed",
            &cancel,
        )
        .unwrap();
    source
        .set_status(
            &ctx,
            &cli_project(),
            WorkTarget::issue(7),
            "not planned",
            &cancel,
        )
        .unwrap();
    source
        .set_status(&ctx, &cli_project(), WorkTarget::issue(7), "open", &cancel)
        .unwrap();
    assert_eq!(
        f.gh_args(),
        [
            "issue comment 7 --repo acme/api --body Run #3 finished.",
            "issue edit 7 --repo acme/api --add-label agent-working",
            "issue edit 7 --repo acme/api --remove-label agent-ready",
            "issue close 7 --repo acme/api --reason completed",
            "issue close 7 --repo acme/api --reason not planned",
            "issue reopen 7 --repo acme/api",
        ]
    );

    let err = source
        .set_status(
            &ctx,
            &cli_project(),
            WorkTarget::issue(7),
            "In review",
            &cancel,
        )
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "GitHub issues can be `open`, `closed` or `not_planned`, not `In review`"
    );
}

#[test]
fn every_label_change_is_tried_and_the_failures_named() {
    let f = Fixture::new();
    f.host.process().stub(
        f.gh.to_str().unwrap(),
        [
            "issue",
            "edit",
            "7",
            "--repo",
            "acme/api",
            "--add-label",
            "missing",
        ],
        ProcessOutput::failed(1, "'missing' not found\n"),
    );
    let err = f
        .source()
        .update_labels(
            &f.ctx(),
            &cli_project(),
            WorkTarget::issue(7),
            &["missing".to_owned(), "bug".to_owned()],
            &[],
            &CancelToken::new(),
        )
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "couldn't add 'missing': GitHub CLI command `gh issue edit` failed: 'missing' not found"
    );
    assert_eq!(f.gh_args().len(), 2, "the second label was still added");
    assert!(
        f.host
            .log()
            .contains(r#"github.gh.failed command="gh issue edit" exit=Some(1)"#)
    );
    assert!(!f.host.log().contains("missing"));
}

fn api(path: &str) -> String {
    format!("https://api.github.com/{path}")
}

#[test]
fn the_token_sign_in_calls_the_rest_api_with_the_picked_token() {
    let f = Fixture::new();
    f.host.secrets().insert_picked("secret-7", "ghp_test_0123");
    f.host.http().respond(
        api("search/issues?q=repo%3Aacme%2Fapi%20is%3Aissue%20is%3Aopen%20label%3Abug&sort=created&order=asc&per_page=100&page=1"),
        HttpFixture::json(&json!({"total_count": 1, "incomplete_results": false, "items": rest_issues([12])})),
    );
    let mut open_only = token_project();
    open_only.settings.insert("completed_days".into(), json!(0));
    let list = f
        .list(&open_only, &[IssueFilterClause::label("bug")])
        .unwrap();
    assert_eq!(
        list.issues.iter().map(|i| i.number).collect::<Vec<_>>(),
        [12]
    );
    assert!(list.server_filtered);
    let request = f.host.http().requests().remove(0);
    assert_eq!(request.method, HttpMethod::Get);
    assert_eq!(
        request.headers.get("Authorization").map(String::as_str),
        Some("Bearer ghp_test_0123")
    );
    assert_eq!(
        request.headers.get("Accept").map(String::as_str),
        Some("application/vnd.github+json")
    );
    assert!(f.host.process().specs().is_empty(), "no gh needed");

    let source = f.source();
    let ctx = f.ctx();
    let cancel = CancelToken::new();
    f.host.http().respond_to(
        HttpMethod::Post,
        api("repos/acme/api/issues/12/comments"),
        HttpFixture::status(201),
    );
    f.host.http().respond_to(
        HttpMethod::Post,
        api("repos/acme/api/issues/12/labels"),
        HttpFixture::status(200),
    );
    f.host.http().respond_to(
        HttpMethod::Delete,
        api("repos/acme/api/issues/12/labels/agent%20ready"),
        HttpFixture::status(404).with_body(r#"{"message":"Label does not exist"}"#),
    );
    f.host.http().respond_to(
        HttpMethod::Patch,
        api("repos/acme/api/issues/12"),
        HttpFixture::status(200),
    );
    source
        .comment_on_issue(
            &ctx,
            &token_project(),
            WorkTarget::issue(12),
            "Done.",
            &cancel,
        )
        .unwrap();
    source
        .update_labels(
            &ctx,
            &token_project(),
            WorkTarget::issue(12),
            &["agent-working".to_owned()],
            &["agent ready".to_owned()],
            &cancel,
        )
        .unwrap();
    source
        .set_status(
            &ctx,
            &token_project(),
            WorkTarget::issue(12),
            "not_planned",
            &cancel,
        )
        .unwrap();
    let sent: Vec<(HttpMethod, String, Option<serde_json::Value>)> = f
        .host
        .http()
        .requests()
        .into_iter()
        .skip(1)
        .map(|request| {
            (
                request.method,
                request.url,
                request
                    .body
                    .map(|body| serde_json::from_slice(&body).unwrap()),
            )
        })
        .collect();
    assert_eq!(
        sent,
        [
            (
                HttpMethod::Post,
                api("repos/acme/api/issues/12/comments"),
                Some(json!({ "body": "Done." }))
            ),
            (
                HttpMethod::Post,
                api("repos/acme/api/issues/12/labels"),
                Some(json!({ "labels": ["agent-working"] }))
            ),
            (
                HttpMethod::Delete,
                api("repos/acme/api/issues/12/labels/agent%20ready"),
                None
            ),
            (
                HttpMethod::Patch,
                api("repos/acme/api/issues/12"),
                Some(json!({ "state": "closed", "state_reason": "not_planned" }))
            ),
        ]
    );
}

#[test]
fn the_token_sign_in_says_when_github_refuses_the_token() {
    let f = Fixture::new();
    f.host.secrets().insert_picked("secret-7", "ghp_invalid");
    f.host.http().respond(
        api("repos/acme/api/issues?state=open&sort=created&direction=asc&per_page=100&page=1"),
        HttpFixture::status(401)
            .with_header("X-RateLimit-Remaining", "0")
            .with_header("X-RateLimit-Reset", "1888888888")
            .with_body(r#"{"message":"Bad credentials","status":"401"}"#),
    );
    assert_eq!(
        f.list(&token_project(), &[]).unwrap_err().to_string(),
        "GitHub authentication failed: HTTP 401: Bad credentials"
    );
    assert!(f.host.log().contains("github.request.failed method=GET endpoint=issues status=401 ratelimit_remaining=0 reset=1888888888"));
    for secret in [
        "ghp_invalid",
        "Bad credentials",
        "state=open",
        "Authorization",
    ] {
        assert!(!f.host.log().contains(secret));
    }
    f.host.http().respond(
        api("repos/acme/api/issues?state=open&sort=created&direction=asc&per_page=100&page=1"),
        HttpFixture::status(404).with_body(r#"{"message":"Not Found"}"#),
    );
    assert_eq!(
        f.list(&token_project(), &[]).unwrap_err().to_string(),
        "GitHub API request `GET repos/acme/api/issues` failed: HTTP 404: Not Found"
    );
}

#[test]
fn the_token_sign_in_needs_a_picked_token_that_still_exists() {
    let f = Fixture::new();
    let unpicked = project(json!({ "repository": "acme/api", "sign_in": "personal_token" }));
    assert!(
        f.list(&unpicked, &[])
            .unwrap_err()
            .to_string()
            .starts_with("No personal access token is picked for this project.")
    );
    assert!(
        f.list(&token_project(), &[])
            .unwrap_err()
            .to_string()
            .contains("is no longer in Settings › Secrets")
    );
    assert!(f.host.http().requests().is_empty());
}

#[test]
fn the_module_can_only_reach_what_its_manifest_asks_for() {
    let f = Fixture::new();
    let ctx = f.ctx();
    let denied = ctx
        .http()
        .get(
            factory_module_api::services::HttpRequest::get("https://example.com/"),
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(denied.to_string().contains("network"), "{denied}");
    assert!(ctx.storage().data_dir().is_err());
    assert!(Path::new(&f.gh).exists());
}

#[test]
fn searches_open_pulls_and_resolves_only_unique_incomplete_hits() {
    use factory_module_api::issues::{WorkKind, find_qualifier};

    let f = Fixture::new();
    let source = f.source();
    let pulls = source.filter_qualifiers(WorkKind::PullRequest);
    let issues = source.filter_qualifiers(WorkKind::Issue);
    for id in standard::ALL
        .into_iter()
        .chain(["involves", "commenter", "linked", "project"])
    {
        assert!(find_qualifier(&pulls, id).is_some(), "{id}");
    }
    assert!(find_qualifier(&pulls, "issue_type").is_none());
    let filters = [
        ("base", "main", false),
        ("head", "docs/", false),
        ("draft", "true", false),
        ("review", "approved", true),
        ("review-requested", "@sam", false),
    ]
    .map(|(id, value, negated)| {
        assert!(find_qualifier(&issues, id).is_none());
        IssueFilterClause::new(find_qualifier(&pulls, id).unwrap(), value, negated)
    });
    f.page("search/issues", 1, json!({"total_count": 6, "items": [
        rest_issue(1),
        {"number": 7, "pull_request": {}, "repository_url": "https://api.github.com/repos/other/api"},
        {"number": 7, "pull_request": {}},
        {"number": 7, "pull_request": {}},
        rest_pull(8),
        {"number": 9, "pull_request": {}, "head": {"ref": "docs/readme"}}
    ]}));
    f.page("repos/acme/api/pulls/7", 1, rest_pull(7));
    f.page("repos/acme/api/pulls/9", 1, rest_pull(9));
    let list = source
        .list_pull_requests(&f.ctx(), &cli_project(), &filters, &CancelToken::new())
        .unwrap();
    assert!(list.server_filtered && list.complete);
    assert_eq!(list.issues.len(), 3);
    for (item, number) in list.issues.iter().zip(7..=9) {
        assert_eq!(item.number, number);
        assert_eq!(
            item.pull_request,
            Some(PullRequest::new(
                "docs/readme",
                "main",
                "0123456789abcdef0123456789abcdef01234567",
                true,
                format!("refs/pull/{number}/head")
            ))
        );
    }
    assert_eq!(f.gh_args().len(), 4);
    assert_eq!(
        &f.gh_args()[..3],
        [
            "api --method GET search/issues -f q=repo:acme/api is:pr is:open base:main head:docs/ draft:true -review:approved review-requested:sam -f sort=created -f order=asc -f per_page=100 -f page=1",
            "api --method GET repos/acme/api/pulls/7",
            "api --method GET repos/acme/api/pulls/9",
        ]
    );
}

#[test]
fn filtered_pulls_report_partial_search_and_reject_missing_git_details() {
    let f = Fixture::new();
    let list = || {
        f.source().list_pull_requests(
            &f.ctx(),
            &cli_project(),
            &[IssueFilterClause::label("docs")],
            &CancelToken::new(),
        )
    };
    f.page(
        "search/issues",
        1,
        json!({"total_count": 1, "incomplete_results": true, "items": [
            {"number": 7, "pull_request": {}}
        ]}),
    );
    f.page("repos/acme/api/pulls/7", 1, rest_pull(7));
    assert!(!list().unwrap().complete);
    f.page("repos/acme/api/pulls/7", 1, json!({"number": 7}));
    assert!(
        list()
            .unwrap_err()
            .to_string()
            .contains("Missing Git details")
    );
}

#[test]
fn discovers_by_closure_time_and_verifies_older_issues_individually() {
    let f = Fixture::new();
    let mut project = cli_project();
    project.settings.insert("completed_days".into(), json!(2));
    let now = chrono::Utc::now();
    let recent = (now - chrono::Duration::days(1)).to_rfc3339();
    let old = (now - chrono::Duration::days(3)).to_rfc3339();
    let older = json!({"number": 8, "state": "closed", "state_reason": "not_planned",
        "closed_at": old, "updated_at": recent});
    f.page("repos/acme/api/issues", 1, rest_issues([1]));
    f.page(
        "repos/acme/api/issues:closed",
        1,
        json!([
            {"number": 7, "state": "closed", "closed_at": recent},
            older,
            {"number": 9, "state": "closed", "closed_at": recent, "pull_request": {}}
        ]),
    );
    let list = f.list(&project, &[]).unwrap();
    assert!(list.complete && !list.server_filtered);
    assert_eq!(list.issues.len(), 2);
    assert!(!list.issues[0].is_completed());
    assert_eq!(list.issues[1].number, 7);
    assert_eq!(list.issues[1].completed_at.as_ref(), Some(&recent));
    f.page("repos/acme/api/issues/8", 1, older);
    let source = f.source();
    let cancel = CancelToken::new();
    let states = source
        .tracker_states(&f.ctx(), &project, WorkKind::Issue, &cancel)
        .unwrap();
    let verified = source
        .lookup_work(&f.ctx(), &project, WorkTarget::issue(8), &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(verified.completed_at, Some(old));
    for (item, expected) in [
        (&list.issues[0], "open"),
        (&list.issues[1], "completed"),
        (&verified, "not_planned"),
    ] {
        let state = item.tracker_state.as_ref().unwrap();
        assert_eq!(state.id, expected);
        assert!(states.contains(state));
        assert_eq!(state.is_final, item.is_completed());
    }
}

#[test]
fn searches_recent_closures_with_provider_filters_and_verifies_merged_pulls() {
    let f = Fixture::new();
    let now = chrono::Utc::now();
    let closed = now.to_rfc3339();
    let merged = (now - chrono::Duration::minutes(1)).to_rfc3339();
    let mut pull = rest_pull(7);
    pull["state"] = json!("closed");
    pull["closed_at"] = json!(closed);
    f.page(
        "search/issues:closed",
        1,
        json!({"total_count": 1, "incomplete_results": true,
        "items": [{"number": 7, "pull_request": {}}]}),
    );
    f.page("repos/acme/api/pulls/7", 1, pull.clone());
    let source = f.source();
    let cancel = CancelToken::new();
    let list = source
        .list_pull_requests(
            &f.ctx(),
            &cli_project(),
            &[IssueFilterClause::raw("review", "approved", false)],
            &cancel,
        )
        .unwrap();
    assert!(list.server_filtered && !list.complete);
    assert!(f.gh_args()[1].contains("is:pr is:closed closed:>="));
    assert!(f.gh_args()[1].contains(" review:approved "));
    assert_eq!(list.issues[0].completed_at.as_ref(), Some(&closed));
    pull["merged_at"] = json!(merged);
    f.page("repos/acme/api/pulls/7", 1, pull);
    let target = WorkTarget {
        kind: WorkKind::PullRequest,
        number: 7,
    };
    let verified = source
        .lookup_work(&f.ctx(), &cli_project(), target, &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(verified.completed_at, Some(merged));
    assert!(verified.pull_request.is_some());
    let states = source
        .tracker_states(&f.ctx(), &cli_project(), target.kind, &cancel)
        .unwrap();
    for (item, expected) in [(&list.issues[0], "closed"), (&verified, "merged")] {
        let state = item.tracker_state.as_ref().unwrap();
        assert_eq!(state.id, expected);
        assert!(state.is_final && states.contains(state));
    }
}

#[test]
fn inaccessible_or_ambiguous_work_is_a_lookup_error() {
    let f = Fixture::new();
    f.host.secrets().insert_picked("secret-7", "ghp_test_0123");
    let lookup = || {
        f.source().lookup_work(
            &f.ctx(),
            &token_project(),
            WorkTarget::issue(7),
            &CancelToken::new(),
        )
    };
    for response in [
        HttpFixture::status(404),
        HttpFixture::status(503),
        HttpFixture::json(&rest_issue(8)),
        HttpFixture::json(&rest_pull(7)),
        HttpFixture::json(&json!({"number": 7})),
        HttpFixture::json(&json!({"number": 7, "state": "closed"})),
        HttpFixture::json(&json!({"number": 7, "state": "closed", "closed_at": "invalid"})),
    ] {
        f.host
            .http()
            .respond(api("repos/acme/api/issues/7"), response);
        assert!(lookup().is_err());
    }
    f.host.http().respond(
        api("repos/acme/api/issues/7"),
        HttpFixture::json(&rest_issue(7)),
    );
    assert!(!lookup().unwrap().unwrap().is_completed());
}

#[test]
fn pull_requests_share_issue_comments_and_labels_but_have_their_own_status() {
    let f = Fixture::new();
    let source = f.source();
    let ctx = f.ctx();
    let cancel = CancelToken::new();
    let target = WorkTarget {
        kind: WorkKind::PullRequest,
        number: 17,
    };
    let write = |project: &IssueProject| {
        source
            .comment_on_issue(&ctx, project, target, "Reviewed", &cancel)
            .unwrap();
        source
            .update_labels(
                &ctx,
                project,
                target,
                &["ready".into()],
                &["waiting".into()],
                &cancel,
            )
            .unwrap();
        for status in ["closed", "open"] {
            source
                .set_status(&ctx, project, target, status, &cancel)
                .unwrap();
        }
        for status in ["merged", "not_planned", "completed"] {
            assert!(matches!(
                source.set_status(&ctx, project, target, status, &cancel),
                Err(ModuleError::InvalidInput { .. })
            ));
        }
    };
    write(&cli_project());
    assert_eq!(
        f.gh_args(),
        [
            "issue comment 17 --repo acme/api --body Reviewed",
            "issue edit 17 --repo acme/api --add-label ready",
            "issue edit 17 --repo acme/api --remove-label waiting",
            "pr close 17 --repo acme/api",
            "pr reopen 17 --repo acme/api",
        ]
    );

    f.host.secrets().insert_picked("secret-7", "ghp_test_0123");
    let expected = [
        (
            HttpMethod::Post,
            "issues/17/comments",
            Some(json!({"body": "Reviewed"})),
        ),
        (
            HttpMethod::Post,
            "issues/17/labels",
            Some(json!({"labels": ["ready"]})),
        ),
        (HttpMethod::Delete, "issues/17/labels/waiting", None),
        (
            HttpMethod::Patch,
            "pulls/17",
            Some(json!({"state": "closed"})),
        ),
        (
            HttpMethod::Patch,
            "pulls/17",
            Some(json!({"state": "open"})),
        ),
    ];
    for (method, path, _) in &expected {
        f.host.http().respond_to(
            *method,
            api(&format!("repos/acme/api/{path}")),
            HttpFixture::status(200),
        );
    }
    write(&token_project());
    let sent = f.host.http().requests();
    assert_eq!(sent.len(), expected.len());
    for (req, (method, path, body)) in sent.iter().zip(expected) {
        assert_eq!(req.method, method);
        assert_eq!(req.url, api(&format!("repos/acme/api/{path}")));
        assert_eq!(
            req.body
                .as_deref()
                .map(|b| serde_json::from_slice::<serde_json::Value>(b).unwrap()),
            body
        );
    }
}
