//! Picker choices through real built-in modules. Only the secret store and HTTP are fakes.

use std::{
    collections::BTreeMap,
    io::Cursor,
    sync::{Arc, Mutex},
    time::Duration,
};

use factory_module_api::{
    CancelToken, ModuleError, ModuleId,
    issues::IssueProject,
    services::{HttpError, HttpMethod, SettingsScope},
    settings::SettingsMap,
};
use factory_module_github as github;
use factory_module_itsaplan as plan;
use factory_module_openrouter as router;
use factory_secrets::{MemoryStore, SecretStore};
use serde_json::{Value, json};

use crate::{
    HostError, ModuleHost, ModuleHostConfig, PickedSecrets, StepRunRequest,
    http::{HttpTransport, TransportResponse},
    lock,
};

#[derive(Default)]
struct Fakes {
    store: MemoryStore,
    reads: Mutex<Vec<String>>,
    sent: Mutex<Vec<String>>,
}

impl Fakes {
    fn put(&self, id: &str, value: &str) {
        self.store.set(id, id, &value.to_owned().into()).unwrap();
    }

    fn check(&self, reads: &[&str], credentials: &[&str]) {
        assert_eq!(*lock(&self.reads), reads);
        assert_eq!(*lock(&self.sent), credentials);
    }
}

impl PickedSecrets for Fakes {
    fn resolve(&self, id: &str) -> Result<Option<secrecy::SecretString>, String> {
        lock(&self.reads).push(id.to_owned());
        self.store.get(id).map_err(|err| err.to_string())
    }
}

impl HttpTransport for Fakes {
    fn send(
        &self,
        _method: HttpMethod,
        url: &str,
        headers: &BTreeMap<String, String>,
        _body: Option<&[u8]>,
        _timeout: Option<Duration>,
    ) -> Result<TransportResponse, HttpError> {
        let (header, body) = match url.split('?').next().unwrap() {
            "https://api.github.com/repos/acme/api/issues" => ("authorization", json!([])),
            "https://plan.example.com/api/me" => ("x-api-key", json!({"authenticated": true})),
            "https://plan.example.com/api/projects" => ("x-api-key", json!([])),
            "https://openrouter.ai/api/v1/key" => ("authorization", json!({"data": {}})),
            "https://openrouter.ai/api/v1/chat/completions" => (
                "authorization",
                json!({"choices": [{"message": {"content": "Hello"}, "finish_reason": "stop"}]}),
            ),
            _ => panic!("unexpected request"),
        };
        let (_, credential) = headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(header))
            .unwrap();
        lock(&self.sent).push(credential.clone());
        Ok(TransportResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: Box::new(Cursor::new(body.to_string())),
        })
    }
}

fn fixture() -> (tempfile::TempDir, ModuleHost, Arc<Fakes>) {
    let home = tempfile::tempdir().unwrap();
    let fakes = Arc::new(Fakes::default());
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules"))
            .with_picked_secrets(fakes.clone())
            .with_transport(fakes.clone()),
        vec![
            Arc::new(github::GitHubModule::new()),
            Arc::new(plan::ItsAPlanModule::new()),
            Arc::new(router::OpenRouterModule::new()),
        ],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    (home, host, fakes)
}

fn map(value: Value) -> SettingsMap {
    serde_json::from_value(value).unwrap()
}

fn denied<T>(result: Result<T, HostError>) {
    assert!(matches!(
        result,
        Err(HostError::Module(ModuleError::Denied { .. }))
    ));
}

#[test]
fn github_sync_uses_the_projects_pick_until_the_token_is_deleted() {
    let (_home, host, fakes) = fixture();
    fakes.put("token-1", "github-token-a");
    let values = map(json!({
        "repository": "acme/api", "sign_in": "personal_token", "token": "token-1",
        "completed_days": 0
    }));
    for id in [1, 2] {
        assert!(
            host.seed_issue_source_settings(github::SOURCE_ID, id, &values)
                .unwrap()
        );
    }
    let sync = |id| {
        host.list_issues(
            github::SOURCE_ID,
            &IssueProject::new(id, "api", "/src/api"),
            &[],
            &CancelToken::new(),
        )
    };
    denied(sync(1));
    host.set_picked_secret(
        &ModuleId::from_static(github::MODULE_ID),
        SettingsScope::Project(1),
        "issues/github/token",
        Some("token-1"),
    )
    .unwrap();
    denied(sync(2));
    fakes.check(&[], &[]);

    sync(1).unwrap();
    fakes.put("token-1", "github-token-b");
    sync(1).unwrap();
    fakes.store.delete("token-1").unwrap();
    assert!(sync(1).unwrap_err().to_string().contains("no longer"));
    // Recreating the same ID after deletion must not revive a stale selection.
    fakes.put("token-1", "github-token-c");
    denied(sync(1));
    fakes.check(
        &["token-1"; 3],
        &["Bearer github-token-a", "Bearer github-token-b"],
    );
}

#[test]
fn its_a_plan_reads_the_pane_key_and_project_override_in_their_own_contexts() {
    let (_home, host, fakes) = fixture();
    let id = ModuleId::from_static(plan::MODULE_ID);
    let project = IssueProject::new(1, "api", "/src/api");
    let values = |key| map(json!({"server": "https://plan.example.com", "api_key": key}));
    let test = |key| {
        host.invoke_module_setting_action(
            plan::MODULE_ID,
            plan::settings::TEST_CONNECTION,
            &values(key),
        )
    };
    fakes.put("default", "plan-default-key");
    fakes.put("override", "plan-project-key");
    host.save_module_settings(plan::MODULE_ID, &values("default"))
        .unwrap();
    host.set_picked_secret(
        &id,
        SettingsScope::Global,
        "settings/api_key",
        Some("default"),
    )
    .unwrap();
    test("default").unwrap();
    host.issue_source_settings_schema(plan::SOURCE_ID, &project)
        .unwrap();

    host.save_issue_source_settings(plan::SOURCE_ID, &project, &values("override"))
        .unwrap();
    host.set_picked_secret(
        &id,
        SettingsScope::Project(1),
        "issues/itsaplan/api_key",
        Some("override"),
    )
    .unwrap();
    host.issue_source_settings_schema(plan::SOURCE_ID, &project)
        .unwrap();
    denied(test("override"));
    fakes.check(
        &["default", "default", "override"],
        &["plan-default-key", "plan-default-key", "plan-project-key"],
    );
}

#[test]
fn openrouter_workflow_inputs_cannot_choose_an_unapproved_key() {
    let (home, host, fakes) = fixture();
    let id = ModuleId::from_static(router::MODULE_ID);
    fakes.put("pane", "openrouter-default");
    fakes.put("step", "openrouter-step");
    let values = map(json!({"api_key": "pane", "default_model": router::DEFAULT_MODEL}));
    host.save_module_settings(router::MODULE_ID, &values)
        .unwrap();
    host.set_picked_secret(&id, SettingsScope::Global, "settings/api_key", Some("pane"))
        .unwrap();
    host.invoke_module_setting_action(
        router::MODULE_ID,
        router::settings::TEST_CONNECTION,
        &values,
    )
    .unwrap();

    let run = |project, key: Option<&str>| {
        let mut inputs = map(json!({"prompt": "Greet me"}));
        if let Some(key) = key {
            inputs.insert("api_key".into(), json!(key));
        }
        host.run_step(
            "bruk.openrouter/model_call",
            StepRunRequest::new("ask", home.path())
                .with_project(project, "api")
                .with_inputs(inputs),
            &|_| {},
            &CancelToken::new(),
        )
    };
    assert_eq!(run(Some(1), None).unwrap().summary, "Hello");
    host.set_picked_secret(
        &ModuleId::from_static(plan::MODULE_ID),
        SettingsScope::Project(1),
        "issues/itsaplan/api_key",
        Some("step"),
    )
    .unwrap();
    denied(run(Some(1), Some("step")));
    let scope = SettingsScope::Project(1);
    let slot = "workflow/chat/ask/api_key";
    host.set_picked_secret(&id, scope, slot, Some("step"))
        .unwrap();
    denied(run(None, Some("step")));
    denied(run(Some(2), Some("step")));
    assert_eq!(run(Some(1), Some("step")).unwrap().summary, "Hello");
    host.set_picked_secret(&id, scope, slot, None).unwrap();
    denied(run(Some(1), Some("step")));
    fakes.check(
        &["pane", "pane", "step"],
        &[
            "Bearer openrouter-default",
            "Bearer openrouter-default",
            "Bearer openrouter-step",
        ],
    );
}
