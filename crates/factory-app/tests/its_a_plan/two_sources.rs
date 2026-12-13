//! One offline project across launches. Only the remote services and the agent
//! are stand-ins. Bruk loads its own modules, workflows, runner and worktrees.
use std::{fs, path::PathBuf, sync::Arc};

use factory_config::{ProjectSettings, ProjectSource};
use factory_core::{
    AppPreferences, ProjectDatabase, RunExecutionState,
    secrets::{EnvScope, Exposure, MemoryStore, SecretKind, SecretRecord, Sharing},
    storage::TwoStoreSecrets,
};
use factory_module_api::{ModuleId, services::SettingsScope};
use factory_modules::{
    SettingsBackend, SqliteSettings,
    testing::{BuiltinAgent, FakeTurnEnd, ModuleUnderTest},
};
use factory_types::{ProjectIntake, ProjectSourceId, WorkKind};
use serde_json::json;
use tempfile::TempDir;

use super::{FakePlan, PROJECT_KEY, SERVER, listed, lock, modules};
use crate::{common::*, local_origin};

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
        *lock(&plan.issues) = vec![listed(12, 2, None)];
        Self {
            temp,
            db_path,
            secrets,
            plan,
        }
    }

    fn start(&self) -> App {
        let agent = BuiltinAgent::Codex;
        let fake = agent.fake().on_prompt(|turn| {
            if turn.prompt_text().contains("Implement the planned changes") {
                fs::write(turn.cwd().unwrap().join("fix.txt"), "Fixed\n").unwrap();
            }
            turn.message("Checked the fix.");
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
  "issue comment 48 --repo REPOSITORY --body "*) printf '%s\n' "$7" >> "$root/comments" ;;
  *) exit 1 ;;
esac
"#;

#[test]
fn automatic_intakes_use_local_services() {
    let fixture = Fixture::new("auto-flow");
    let mut app = fixture.start();
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for("Review gate").unwrap();
    app.press("id:inbox-approve-review").unwrap();
    wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    app.wait_until_idle().unwrap();
    assert!(fixture.temp.path().join("pull.json").exists());

    drop(app);
    let mut app = fixture.start();
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for("Review findings").unwrap();
    app.press("id:inbox-approve-review").unwrap();
    wait_for_run_saved(&mut app, 2, RunExecutionState::Succeeded);
    app.wait_until_idle().unwrap();
    assert!(fixture.temp.path().join("comments").exists());
}
