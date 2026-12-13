//! One offline project across launches. Only the remote services and the agent
//! are stand-ins. Bruk loads its own modules, workflows, runner and worktrees.
use std::{fs, path::PathBuf, sync::Arc};

use factory_config::{ProjectSettings, ProjectSource};
use factory_core::{
    AppPreferences, ProjectDatabase, RunExecutionState,
    secrets::{EnvScope, Exposure, MemoryStore, SecretKind, SecretRecord, Sharing},
    storage::TwoStoreSecrets,
};
use factory_module_api::{
    ModuleId,
    services::{HttpMethod, SettingsScope},
};
use factory_modules::{
    SettingsBackend, SqliteSettings,
    testing::{BuiltinAgent, FakeTurnEnd, ModuleUnderTest},
};
use factory_types::{ProjectIntake, ProjectSourceId, WorkKey, WorkKind};
use serde_json::json;
use tempfile::TempDir;

use super::{FakePlan, PROJECT_KEY, SERVER, listed, lock, modules, yesterday};
use crate::{common::*, local_origin};

const FINDINGS: &str = "The change to fix.txt looks good. No issues found.";

struct Fixture {
    temp: TempDir,
    db_path: PathBuf,
    secrets: Arc<MemoryStore>,
    plan: Arc<FakePlan>,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        let repo = temp.path().join(name);
        fs::create_dir(&repo).unwrap();
        fs::write(repo.join("README.md"), "Initial version\n").unwrap();
        let git = local_origin(&repo);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["clone", "--bare", ".", "../remote.git"]);
        git(&[
            "remote",
            "set-url",
            "origin",
            temp.path().join("remote.git").to_str().unwrap(),
        ]);

        let bin = temp.path().join("bin");
        fs::create_dir(&bin).unwrap();
        write_fake_cli(
            &bin,
            "gh",
            &GH.replace("REPOSITORY", &format!("acme/{name}")),
        );
        // The built-in Fix issue runs this check in the implementer's worktree.
        write_fake_cli(
            &bin,
            "cargo",
            "#!/bin/sh\ntest \"$*\" = 'test --workspace' && test -f fix.txt\n",
        );

        let db = ProjectDatabase::open(&db_path).unwrap();
        let project = db.register_project(name, &repo, "main", "").unwrap();
        let secrets = Arc::new(MemoryStore::new());
        let key = db
            .create_keychain_secret(
                secrets.as_ref(),
                SecretRecord::new_keychain(
                    "PLAN_KEY",
                    SecretKind::Env {
                        scope: EnvScope::App {
                            shared_with: Sharing::AllProjects,
                        },
                        exposure: Exposure::AgentAndSteps,
                    },
                    100,
                ),
                &PROJECT_KEY.to_owned().into(),
                None,
            )
            .unwrap();
        SqliteSettings::open(&db_path)
            .unwrap()
            .save(
                &ModuleId::from_static(factory_module_itsaplan::MODULE_ID),
                SettingsScope::Project(project.id),
                &[
                    ("server".into(), json!(SERVER)),
                    ("project".into(), json!("acme.MKT")),
                    ("api_key".into(), json!(key.id.to_string())),
                ]
                .into(),
            )
            .unwrap();

        let mut settings = ProjectSettings::empty(name, repo.to_str().unwrap(), "main");
        settings.default_provider = BuiltinAgent::Codex.provider_id();
        let mut prefs = AppPreferences::empty();
        prefs.add_agent_account(&settings.default_provider);
        db.save_preferences(&prefs).unwrap();
        settings.github_repo = format!("acme/{name}");
        settings.auto_start_matching_work = true;
        settings.comment_with_run_summary = false;
        settings
            .sources
            .add(ProjectSource::new(
                ProjectSourceId::new("itsaplan"),
                "itsaplan",
            ))
            .unwrap();
        for (module, kind, workflow) in [
            ("itsaplan", WorkKind::Issue, "Fix issue"),
            ("github", WorkKind::PullRequest, "Review a pull request"),
        ] {
            let id = ProjectSourceId::new(module);
            let source = settings.sources.settings_mut(&id).unwrap();
            source.add_working_label = false;
            source.apply_sync_success(kind, 0, factory_github::current_unix_seconds());
            let mut intake = ProjectIntake::new(module, id, kind);
            intake.workflow_name = Some(workflow.into());
            settings.intakes.add(intake).unwrap();
        }
        db.save_project_settings(project.id, &settings).unwrap();
        let plan = Arc::new(FakePlan::default());
        *lock(&plan.issues) = vec![listed(12, 2, None), listed(48, 4, Some(&yesterday()))];
        Self {
            temp,
            db_path,
            secrets,
            plan,
        }
    }

    fn start(&self) -> App {
        let agent = BuiltinAgent::Codex;
        let reviewed = self.temp.path().join("reviewed");
        let fake = agent.fake().on_prompt(move |turn| {
            if turn.prompt_text().contains("Implement the planned changes") {
                fs::write(turn.cwd().unwrap().join("fix.txt"), "Fixed\n").unwrap();
            }
            if turn
                .prompt_text()
                .contains("Review the pull request in this checkout")
            {
                assert_eq!(
                    fs::read_to_string(turn.cwd().unwrap().join("fix.txt")).unwrap(),
                    "Fixed\n"
                );
                let head = std::process::Command::new("git")
                    .current_dir(turn.cwd().unwrap())
                    .args(["rev-parse", "HEAD"])
                    .output()
                    .unwrap();
                assert!(head.status.success(), "{head:?}");
                fs::write(&reviewed, head.stdout).unwrap();
                turn.message(FINDINGS);
            } else {
                turn.message("Checked the fix.");
            }
            FakeTurnEnd::end_turn()
        });
        let mut loaded = modules(&self.plan);
        loaded.push(ModuleUnderTest::new(agent, fake).module());
        let _modules = use_modules(loaded);
        let mut app = start_with_db_path_and_secret_store(
            self.db_path.clone(),
            self.temp.path().join("bin").into_os_string(),
            self.secrets.clone(),
        );
        wait_for_event(&mut app, |event| {
            matches!(event, AppEvent::ModuleHostStarted)
        });
        app
    }
}

// gh runs both from the GitHub module and from Fix issue's shell step.
// Publish the PR only once its branch really exists on the remote.
const GH: &str = r#"#!/bin/sh
set -eu
root=$(dirname "$0")/..
echo "$*" >> "$root/gh.log"
case "$*" in
  "pr list "*) if test -f "$root/pull.json"; then echo https://github.com/REPOSITORY/pull/48; fi ;;
  "pr create --head "*)
    sha=$(git --git-dir="$root/remote.git" rev-parse --verify "refs/heads/$4")
    git --git-dir="$root/remote.git" update-ref refs/pull/48/head "$sha"
    printf '[{"number":48,"title":"Fix issue","state":"open","author_association":"MEMBER","user":{"login":"ada"},"base":{"ref":"main"},"head":{"ref":"%s","sha":"%s"}}]\n' "$4" "$sha" > "$root/pull.tmp"
    mv "$root/pull.tmp" "$root/pull.json"
    echo https://github.com/REPOSITORY/pull/48 ;;
  api*state=closed*) echo '[]' ;;
  api*repos/REPOSITORY/pulls*)
    if test -f "$root/pull.json"; then cat "$root/pull.json"; else echo '[]'; fi ;;
  "issue comment "*) printf '%s\n' "$*" >> "$root/comments" ;;
  *) exit 1 ;;
esac
"#;

#[test]
fn fix_plan_issue_then_review_the_pushed_pull_request_after_restart() {
    let fixture = Fixture::new("auto-flow");
    let root = fixture.temp.path();
    let pull = root.join("pull.json");
    let comments = root.join("comments");
    let mut app = fixture.start();
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for("Review gate").unwrap();
    assert!(!pull.exists());
    app.press("id:inbox-approve-review").unwrap();
    let fix_id = wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    app.wait_until_idle().unwrap();
    drop(app);

    let db = ProjectDatabase::open(&fixture.db_path).unwrap();
    let fix = db.get_workflow_run_by_id(&fix_id).unwrap().unwrap();
    let plan_issue =
        |number| WorkKey::new(ProjectSourceId::new("itsaplan"), WorkKind::Issue, number);
    assert_eq!(fix.work_key, Some(plan_issue(12)));
    assert_eq!(fix.workflow_name, "Fix issue");
    let pulls: serde_json::Value = serde_json::from_slice(&fs::read(pull).unwrap()).unwrap();
    assert_eq!(pulls[0]["number"], 48);
    assert_eq!(pulls[0]["head"]["ref"], fix.branch_name);
    assert_ne!(fix.branch_name, "main");
    assert!(!root.join("auto-flow/fix.txt").exists());
    // Completed MKT-48 is already in the queue when GitHub first lists PR #48.
    let queue = db.load_project_work_queue(fix.project_id).unwrap().unwrap();
    assert_eq!(
        queue.work_item(&plan_issue(48)).unwrap().key.as_deref(),
        Some("MKT-48")
    );
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 1);

    let before_review = fixture.plan.sent();
    let mut app = fixture.start();
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for("Review findings").unwrap();
    assert!(app.screen().texts().iter().any(|text| {
        text.contains("Approve to post the following comment on pull request #48.")
            && text.trim_end().ends_with(FINDINGS)
    }));
    assert_eq!(
        pulls[0]["head"]["sha"],
        fs::read_to_string(root.join("reviewed")).unwrap().trim()
    );
    assert!(!comments.exists());
    app.press("role:button[Approve]").unwrap();
    let review_id = wait_for_run_saved(&mut app, 2, RunExecutionState::Succeeded);
    app.wait_until_idle().unwrap();
    let review = db.get_workflow_run_by_id(&review_id).unwrap().unwrap();
    assert_eq!(review.workflow_name, "Review a pull request");
    assert_eq!(
        review.work_key,
        Some(WorkKey::new(
            ProjectSourceId::new("github"),
            WorkKind::PullRequest,
            48
        ))
    );
    assert_eq!(
        fs::read_to_string(comments).unwrap(),
        format!("issue comment 48 --repo acme/auto-flow --body {FINDINGS}\n")
    );
    for request in &lock(&fixture.plan.requests)[before_review..] {
        assert_eq!(request.method, HttpMethod::Get, "{}", request.url);
    }
}
