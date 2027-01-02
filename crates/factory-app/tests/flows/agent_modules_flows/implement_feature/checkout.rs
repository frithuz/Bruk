use super::*;
use factory_types::{ProjectSourceId, WorkKey, WorkKind};
use std::os::unix::fs::PermissionsExt;

macro_rules! definition {
    ($file:literal) => {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../.agents/bruk/",
            $file
        ))
    };
}
pub(super) const WORKFLOW: &str = definition!("workflows/implement-feature.yaml");
pub(super) const COMPOSITE: &str = definition!("composites/mergeability.yaml");

pub(super) fn issue() -> WorkKey {
    WorkKey::new(ProjectSourceId::new("github"), WorkKind::Issue, 71)
}

fn executable(path: PathBuf, script: &str) {
    fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

/// Leave enough lines unchanged to keep both hunks separate in Changes.
pub(super) fn contents(value: &str) -> String {
    let mut result = format!("{} heading\n", value);
    for i in 1..=100 {
        result.push_str(&format!(
            "{} row {i}\n",
            if i <= 24 || i > 90 { value } else { "stable" }
        ));
    }
    result.push_str(&format!("{} final hunk\n", value));
    result
}

pub(super) fn create(root: &Path) {
    let repo = root.join("project");
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    init_repo(&repo);
    let local = repo.join(".agents/bruk");
    for dir in ["workflows", "composites", "agents", "scripts"] {
        fs::create_dir_all(local.join(dir)).unwrap();
    }
    for (path, source) in [
        ("workflows/implement-feature.yaml", WORKFLOW),
        ("composites/mergeability.yaml", COMPOSITE),
        (
            "scripts/snapshot-feature.sh",
            definition!("scripts/snapshot-feature.sh"),
        ),
    ] {
        fs::write(local.join(path), source).unwrap();
    }
    for name in [
        "issue-challenger",
        "issue-updater",
        "issue-closer",
        "red",
        "green",
        "helper",
        "refactor",
        "mergeability-fixer",
        "mergeability-reviewer",
        "mergeability-assessor",
        "pull-request",
    ] {
        let sub = if name == "green" {
            "subagents: [helper]\n"
        } else {
            ""
        };
        let sandbox = match name {
            "red" | "green" | "mergeability-fixer" | "helper" => "workspace_write",
            _ => "read_only",
        };
        let agent = format!(
            "---\nname: {name}\ndescription: Local fixture {name}.\n\
            provider: claude\nsandbox: {sandbox}\n{sub}---\nWork offline.\n"
        );
        fs::write(local.join(format!("agents/{name}.md")), agent).unwrap();
    }
    fs::write(repo.join("labels.txt"), contents("original")).unwrap();
    // The real install guard expects the upstream URL. Only that query
    // sees this answer. All Git operations use the local origin.
    executable(
        bin.join("git"),
        r#"case "$*" in
    "remote get-url --all origin") echo https://github.com/frithuz/Bruk.git ;;
    push*|fetch*|pull*|clone*|*://*|*git@*) echo "$1" >> "$FIXTURE/unexpected"; exit 82 ;;
    *) exec /usr/bin/git "$@" ;;
esac"#,
    );
    executable(
        bin.join("pnpm"),
        r#"test "$*" = 'install --frozen-lockfile --ignore-scripts'
echo install >> "$FIXTURE/setup""#,
    );
    executable(
        local.join("scripts/verify-workspace.sh"),
        r#"
echo verify >> "$FIXTURE/verification"
if grep -q '^first heading' labels.txt; then
    echo 'Verify repeated whitespace' >&2
    exit 100
fi
grep -q '^repaired heading\|^reviewed heading' labels.txt
echo 'All checks passed.'"#,
    );
    executable(
        local.join("scripts/open-pull-request.sh"),
        "echo publish >> \"$FIXTURE/unexpected\"\nexit 91",
    );
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "Offline project"]);
    add_origin(&repo, &root.join("origin"));
    let path = root.join("factory.db");
    add_agents(&path, &[AgentProviderId::from_static("claude")]);
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db.register_project(PROJECT, &repo, "main", "").unwrap();
    let mut settings =
        factory_config::ProjectSettings::empty(PROJECT, repo.to_str().unwrap(), "main");
    settings.use_isolated_worktrees = true;
    settings.auto_start_matching_work = false;
    for (key, value) in [
        ("FIXTURE", root.display().to_string()),
        ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
        ("GIT_CONFIG_GLOBAL", "/dev/null".into()),
        ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ("GIT_ALLOW_PROTOCOL", "file".into()),
    ] {
        settings.add_env_var(key, &value, false).unwrap();
    }
    db.save_project_settings(project.id, &settings).unwrap();
    let mut queue = factory_github::ProjectWorkQueue::empty(PROJECT);
    queue.apply_issues(
        "Offline",
        &[
            Issue::new(71, "Normalize labels", "https://example.invalid/71")
                .with_author("reader")
                .with_author_trusted(true)
                .with_key("LOCAL-71"),
        ],
    );
    assert_eq!(queue.known_issue(&issue()).unwrap().reference(), "LOCAL-71");
    db.save_project_work_queue(project.id, &queue).unwrap();
}
