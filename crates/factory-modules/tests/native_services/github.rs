//! GitHub's real provider against a temporary gh executable on the host's tool path.
use super::*;
use factory_module_api::{
    issues::{
        IssueFilterClause, IssueList, IssueProject, IssueSourceProvider, WorkKind, WorkTarget,
    },
    verification::OperationId,
};
use factory_module_github::{GitHubModule, GitHubSource, MODULE_ID, SOURCE_ID, settings};
use factory_modules::IssueSourceInfo;
use std::io::Write;

// Bruk reserves the built-in module's ID. Keep the provider and its source ID unchanged.
#[derive(Default)]
pub(super) struct External(GitHubModule);

impl Module for External {
    fn manifest(&self) -> ModuleManifest {
        let mut manifest = self.0.manifest();
        manifest.id = ModuleId::from_static("acme.github");
        manifest
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        self.0.issue_sources()
    }
}

pub(super) fn fake_gh(executable: &Path) {
    assert_eq!(env::var("GH_PROMPT_DISABLED").unwrap(), "1");
    let args: Vec<_> = env::args().skip(1).collect();
    let mut calls = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(executable.with_file_name("calls.jsonl"))
        .unwrap();
    writeln!(calls, "{}", json!(args)).unwrap();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let answer = match args.as_slice() {
        ["api", "--method", "GET", "search/issues", ..] => json!({
            "total_count": 2, "incomplete_results": false,
            "items": [
                {
                    "number": 31, "title": "Retry on timeout", "state": "open",
                    "repository_url": "https://api.github.com/repos/acme/web",
                    "labels": [{"name":"agent ready"}], "user": {"login":"sam"},
                    "author_association": "COLLABORATOR"
                },
                {
                    "number": 9, "title": "Wrong repository", "state": "open",
                    "repository_url": "https://api.github.com/repos/other/web"
                }
            ]
        }),
        ["api", "--method", "GET", "repos/acme/web/pulls", ..] => json!([{
            "number": 42, "title": "Fix retry", "state": "open", "draft": true,
            "user": {"login":"guest"}, "author_association":"NONE",
            "head": {"ref":"fix", "sha":"a".repeat(40), "repo":{"full_name":"guest/web"}},
            "base": {"ref":"main", "repo":{"full_name":"acme/web"}}
        }]),
        ["issue", "comment" | "edit", ..] | ["pr", "close", ..] => return,
        _ => panic!("unexpected gh arguments: {args:?}"),
    };
    println!("{answer}");
}

fn exercise(remote: bool) -> (SettingsSchema, IssueList, IssueList) {
    let root = tempfile::tempdir().unwrap();
    let modules = root.path().join("modules");
    let bin = root.path().join("bin");
    fs::create_dir(&bin).unwrap();
    install_test_binary(&bin.join(format!("gh{}", env::consts::EXE_SUFFIX)));
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(&modules).with_tool_path([bin.clone()]),
        if remote {
            vec![]
        } else {
            vec![Arc::new(GitHubModule::new())]
        },
    ));
    let module = if remote {
        let external = External::default();
        install(&host, &modules, "github-peer", &external);
        start_peer(&host);
        external.manifest().id
    } else {
        ModuleId::from_static(MODULE_ID)
    };
    assert_eq!(
        host.issue_sources(),
        [IssueSourceInfo::read(
            &module,
            "GitHub",
            &GitHubSource::new()
        )]
    );
    let project =
        IssueProject::new(7, "Web", root.path()).with_git_remote_url("git@github.com:acme/web.git");
    let schema = host
        .issue_source_settings_schema(SOURCE_ID, &project)
        .unwrap();
    let mut values = schema.defaults();
    assert_eq!(values[settings::REPOSITORY], "acme/web");
    assert_eq!(values[settings::SIGN_IN], settings::SIGN_IN_GH_CLI);
    values.insert(settings::COMPLETED_DAYS.into(), json!(0));
    host.save_issue_source_settings(SOURCE_ID, &project, &values)
        .unwrap();

    let cancel = CancelToken::new();
    let filters = [IssueFilterClause::label("agent ready")];
    let issues = host
        .list_issues(SOURCE_ID, &project, &filters, &cancel)
        .unwrap();
    assert_eq!(issues.source_label, "acme/web");
    assert!(issues.server_filtered && issues.complete);
    assert_eq!(issues.issues.len(), 1);
    assert_eq!(issues.issues[0].number, 31);
    assert!(issues.issues[0].author_trusted);
    let pulls = host
        .list_pull_requests(SOURCE_ID, &project, &[], &cancel)
        .unwrap();
    assert_eq!(pulls.issues.len(), 1);
    let pull = &pulls.issues[0];
    assert!(!pull.author_trusted);
    assert_eq!(
        pull.pull_request.as_ref().unwrap().fetch_ref,
        "refs/pull/42/head"
    );

    let issue = WorkTarget::issue(31);
    let id = OperationId::from_digest([0x73; 32]);
    host.comment_for_module_operation(
        (SOURCE_ID, &module),
        &project,
        issue,
        "Build passed.\nSee #42.",
        id,
        &cancel,
    )
    .unwrap();
    assert_eq!(host.verify_comment(SOURCE_ID, id, &cancel), None);
    host.update_issue_labels(
        SOURCE_ID,
        &project,
        issue,
        &["tested".into()],
        &["agent ready".into()],
        &cancel,
    )
    .unwrap();
    let review = WorkTarget {
        kind: WorkKind::PullRequest,
        number: 42,
    };
    host.set_issue_status(SOURCE_ID, &project, review, "closed", &cancel)
        .unwrap();
    host.shutdown();

    // Check every argv boundary, destination and write count independently of the SDK.
    let calls: Vec<Vec<String>> = fs::read_to_string(bin.join("calls.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let expected: &[&[&str]] = &[
        &[
            "api",
            "--method",
            "GET",
            "search/issues",
            "-f",
            r#"q=repo:acme/web is:issue is:open label:"agent ready""#,
            "-f",
            "sort=created",
            "-f",
            "order=asc",
            "-f",
            "per_page=100",
            "-f",
            "page=1",
        ],
        &[
            "api",
            "--method",
            "GET",
            "repos/acme/web/pulls",
            "-f",
            "state=open",
            "-f",
            "sort=created",
            "-f",
            "direction=asc",
            "-f",
            "per_page=100",
            "-f",
            "page=1",
        ],
        &[
            "issue",
            "comment",
            "31",
            "--repo",
            "acme/web",
            "--body",
            "Build passed.\nSee #42.",
        ],
        &[
            "issue",
            "edit",
            "31",
            "--repo",
            "acme/web",
            "--add-label",
            "tested",
        ],
        &[
            "issue",
            "edit",
            "31",
            "--repo",
            "acme/web",
            "--remove-label",
            "agent ready",
        ],
        &["pr", "close", "42", "--repo", "acme/web"],
    ];
    assert_eq!(calls, expected);
    (schema, issues, pulls)
}

pub(super) fn parity() {
    assert_eq!(exercise(false), exercise(true));
}
