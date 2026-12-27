//! One offline project across launches. Only the remote services and the agent
//! are stand-ins. Bruk loads its own modules, workflows, runner and worktrees.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use factory_config::{ProjectSettings, ProjectSource};
use factory_core::{
    AppPreferences, ProjectDatabase, RunExecutionState,
    secrets::{EnvScope, Exposure, MemoryStore, SecretKind, SecretRecord, Sharing},
    storage::TwoStoreSecrets,
};
use factory_github::WorkQueueStage;
use factory_module_api::{
    ModuleId,
    issues::IssueFilterClause,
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
use crate::{common::*, workflows_flows::local_origin};

const FINDINGS: &str = "The change to fix.txt looks good. No issues found.";

enum Review {
    Builtin,
    Handoff,
}

struct Fixture {
    temp: TempDir,
    db_path: PathBuf,
    secrets: Arc<MemoryStore>,
    plan: Arc<FakePlan>,
}

/// Points project `project` at the fake It's a Plan, with a key of its own. Gives the store that
/// holds the key, for the app to start with.
pub(super) fn connect_plan(db: &ProjectDatabase, db_path: &Path, project: u64) -> Arc<MemoryStore> {
    let secrets = Arc::new(MemoryStore::new());
    let resolver = factory_core::secrets::SecretResolver::new(
        secrets.clone(),
        db.build_secrets_metadata_snapshot(&factory_core::AppPreferences::empty())
            .unwrap(),
    );
    let key = db
        .create_managed(
            &resolver,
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
            &resolver.destinations()[0],
            &PROJECT_KEY.to_owned().into(),
            None,
        )
        .unwrap();
    let store = SqliteSettings::open(db_path).unwrap();
    let module = ModuleId::from_static(factory_module_itsaplan::MODULE_ID);
    let scope = SettingsScope::Project(project);
    let reference = key.id.to_string();
    store
        .save(
            &module,
            scope,
            &[
                ("server".into(), json!(SERVER)),
                ("project".into(), json!("acme.MKT")),
                ("api_key".into(), json!(reference)),
            ]
            .into(),
        )
        .unwrap();
    // This fixture skips the picker UI. Seed its project-scoped selection separately.
    store
        .set_picked_secret(&module, scope, "issues/itsaplan/api_key/", Some(&reference))
        .unwrap();
    secrets
}

impl Fixture {
    fn new(name: &str, review: Review) -> Self {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        let repo = temp.path().join(name);
        fs::create_dir(&repo).unwrap();
        fs::write(repo.join("README.md"), "Initial version\n").unwrap();
        if let Review::Handoff = review {
            let workflows = repo.join(".agents/bruk/workflows");
            fs::create_dir_all(&workflows).unwrap();
            fs::write(
                workflows.join("review.yaml"),
                r#"id: review
meta:
  bruk:
    name: Review and label
    inputs:
      pr: {type: pull_request, required: true}
initial: Check
states:
  Check:
    meta: {bruk: {name: Check fix and hand off}}
    invoke:
      id: review
      src: bruk.shell
      input:
        env:
          PR: "{{ inputs.pr.number }}"
        command: grep -qx Fixed fix.txt && gh pr edit "$PR" --remove-label review --add-label reviewed
      onDone: {target: done}
  done: {type: final}
"#,
            )
            .unwrap();
            fs::write(
                workflows.join("verify.yaml"),
                r#"id: verify
meta:
  bruk:
    name: Verify reviewed PR
    inputs:
      pr: {type: pull_request, required: true}
initial: Check
states:
  Check:
    meta: {bruk: {name: Check the proposed commit}}
    invoke:
      id: verify
      src: bruk.shell
      input:
        command: git show HEAD:fix.txt | grep -qx Fixed
      onDone: {target: done}
  done: {type: final}
"#,
            )
            .unwrap();
        }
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
        let secrets = connect_plan(&db, &db_path, project.id);

        let mut settings = ProjectSettings::empty(name, repo.to_str().unwrap(), "main");
        settings.default_provider = BuiltinAgent::Codex.provider_id();
        let mut prefs = AppPreferences::empty();
        prefs.add_agent_account(&settings.default_provider);
        db.save_preferences(&prefs).unwrap();
        settings.github_repo = format!("acme/{name}");
        settings.auto_start_matching_work = true;
        settings
            .sources
            .add(ProjectSource::new(
                ProjectSourceId::new("itsaplan"),
                "itsaplan",
            ))
            .unwrap();
        let mut route = |module: &str, kind, label: Option<&str>, workflow: &str| {
            let id = ProjectSourceId::new(module);
            let source = settings.sources.settings_mut(&id).unwrap();
            source.add_working_label = false;
            source.apply_sync_success(kind, 0, factory_github::current_unix_seconds());
            let mut intake = ProjectIntake::new(workflow, id, kind);
            intake.workflow_name = Some(workflow.into());
            if let Some(label) = label {
                intake.filters.push(IssueFilterClause::label(label));
            }
            settings.intakes.add(intake).unwrap();
        };
        route("itsaplan", WorkKind::Issue, None, "Fix issue");
        match review {
            Review::Builtin => route(
                "github",
                WorkKind::PullRequest,
                None,
                "Review a pull request",
            ),
            Review::Handoff => {
                route(
                    "github",
                    WorkKind::PullRequest,
                    Some("review"),
                    "Review and label",
                );
                route(
                    "github",
                    WorkKind::PullRequest,
                    Some("reviewed"),
                    "Verify reviewed PR",
                );
            }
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

    fn approve_fix(&self) -> String {
        let mut app = self.start();
        app.press("id:sidebar-inbox-btn").unwrap();
        app.wait_for("Review gate").unwrap();
        assert!(!self.temp.path().join("pull.json").exists());
        app.press("id:inbox-approve-review").unwrap();
        let fix_id = wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
        app.wait_until_idle().unwrap();
        fix_id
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
if test -f "$root/offline"; then echo "GitHub unavailable" >&2; exit 1; fi
case "$*" in
  "pr list "*) if test -f "$root/pull.json"; then echo https://github.com/REPOSITORY/pull/48; fi ;;
  "pr create --head "*)
    sha=$(git --git-dir="$root/remote.git" rev-parse --verify "refs/heads/$4")
    git --git-dir="$root/remote.git" update-ref refs/pull/48/head "$sha"
    printf '[{"number":48,"title":"Fix issue","state":"open","labels":[{"name":"review"}],"author_association":"MEMBER","user":{"login":"ada"},"base":{"ref":"main"},"head":{"ref":"%s","sha":"%s"}}]\n' "$4" "$sha" > "$root/pull.tmp"
    mv "$root/pull.tmp" "$root/pull.json"
    echo https://github.com/REPOSITORY/pull/48 ;;
  "pr edit 48 --remove-label review --add-label reviewed")
    sed 's/"name":"review"/"name":"reviewed"/' "$root/pull.json" > "$root/pull.tmp"
    mv "$root/pull.tmp" "$root/pull.json" ;;
  api*repos/REPOSITORY/pulls/48)
    pull="$root/pull.json"
    test -f "$pull" || pull="$root/merged.json"
    sed -e 's/^\[//' -e 's/\]$//' "$pull" ;;
  api*state=closed*)
    if test -f "$root/merged.json"; then cat "$root/merged.json"; else echo '[]'; fi ;;
  api*repos/REPOSITORY/pulls*)
    if test -f "$root/pull.json"; then cat "$root/pull.json"; else echo '[]'; fi ;;
  "issue comment "*) printf '%s\n' "$*" >> "$root/comments" ;;
  *) exit 1 ;;
esac
"#;

#[test]
fn fix_plan_issue_then_review_the_pushed_pull_request_after_restart() {
    let fixture = Fixture::new("auto-flow", Review::Builtin);
    let root = fixture.temp.path();
    let pull = root.join("pull.json");
    let comments = root.join("comments");
    let fix_id = fixture.approve_fix();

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

#[test]
fn review_hands_off_by_label_and_only_the_trackers_finish_the_work() {
    use WorkQueueStage::{Done, WorkedOn};
    let fixture = Fixture::new("handoff", Review::Handoff);
    let root = fixture.temp.path();
    let db = ProjectDatabase::open(&fixture.db_path).unwrap();
    let fix_id = fixture.approve_fix();

    let fix = db.get_workflow_run_by_id(&fix_id).unwrap().unwrap();
    let issue = WorkKey::new(ProjectSourceId::new("itsaplan"), WorkKind::Issue, 12);
    let pr = WorkKey::new(ProjectSourceId::new("github"), WorkKind::PullRequest, 48);
    assert_eq!(fix.work_key.as_ref(), Some(&issue));
    let queue = || db.load_project_work_queue(fix.project_id).unwrap().unwrap();
    assert_eq!(queue().work_item(&issue).unwrap().stage, WorkedOn);
    let check = |plan_stage, pr_stage, number| {
        let q = queue();
        let plan = q.work_item(&issue).unwrap();
        let pull = q.work_item(&pr).unwrap();
        assert_eq!((plan.stage, plan.run_number), (plan_stage, Some(1)));
        assert_eq!((pull.stage, pull.run_number), (pr_stage, Some(number)));
        assert_eq!(db.list_all_workflow_runs().unwrap().len(), number as usize);
    };

    // Each launch syncs the trackers. The first review edits GitHub, so only
    // the following sync can see the label that admits the verification run.
    for (number, workflow) in [(2, "Review and label"), (3, "Verify reviewed PR")] {
        let mut app = fixture.start();
        let id = wait_for_run_saved(&mut app, number, RunExecutionState::Succeeded);
        app.wait_until_idle().unwrap();
        let run = db.get_workflow_run_by_id(&id).unwrap().unwrap();
        assert_eq!(run.workflow_name, workflow);
        assert_eq!(run.work_key.as_ref(), Some(&pr));
        check(WorkedOn, WorkedOn, number);
    }
    assert!(!root.join("comments").exists());
    let pull = root.join("pull.json");
    let mut pulls: serde_json::Value = serde_json::from_slice(&fs::read(&pull).unwrap()).unwrap();
    assert_eq!(pulls[0]["labels"][0]["name"], "reviewed");
    lock(&fixture.plan.issues)[0] = listed(12, 4, Some(&yesterday()));
    fixture.start().wait_until_idle().unwrap();
    check(Done, WorkedOn, 3);

    pulls[0]["state"] = json!("closed");
    assert!(queue().merge_history().confirmed.is_empty());
    pulls[0]["merged_at"] = json!(chrono::Utc::now().to_rfc3339());
    fs::write(root.join("merged.json"), pulls.to_string()).unwrap();
    fs::remove_file(pull).unwrap();
    {
        let mut app = fixture.start();
        app.wait_until_idle().unwrap();
        check(Done, Done, 3);
        app.press("id:sidebar-dashboard-btn").unwrap();
        app.wait_for("id:dashboard-merges >> text:1").unwrap();
    }

    fs::write(root.join("offline"), "").unwrap();
    lock(&fixture.plan.issues).push(listed(14, 2, None));
    let mut app = fixture.start();
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for("Review gate").unwrap();
    app.wait_until_idle().unwrap();
    let settings = db.load_project_settings(fix.project_id).unwrap().unwrap();
    let source = |name| &settings.sources.by_module(name).unwrap().settings;
    assert!(
        source("github")
            .last_error
            .as_deref()
            .unwrap()
            .contains("GitHub unavailable")
    );
    assert!(source("itsaplan").last_error.is_none());
    let next = WorkKey::new(ProjectSourceId::new("itsaplan"), WorkKind::Issue, 14);
    let q = queue();
    let admitted = q.work_item(&next).unwrap();
    assert_eq!(admitted.run_number, Some(4));
    assert_eq!(admitted.workflow_name, "Fix issue");
    assert_eq!(q.work_item(&pr).unwrap().stage, Done);
}
