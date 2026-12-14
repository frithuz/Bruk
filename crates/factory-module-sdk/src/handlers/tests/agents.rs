use factory_module_api::{
    ProgressReport, ProgressSink,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentSession, AgentSessionCallbacks,
        AgentStatus, AuthEvent, AuthEventSink, AuthStatus, InstallRequest, InstallStatus,
        SessionStartRequest, SignInRequest,
    },
    settings::{SelectChoice, SettingAction, SettingsSection},
};

use super::*;

struct Agents(mpsc::Sender<CancelToken>);

impl Module for Agents {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("test.agents"), "Agents", "1")
            .with_agent_provider(AgentProviderId::from_static("first"))
            .with_agent_provider(AgentProviderId::from_static("second"))
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![
            Arc::new(Agent("second", self.0.clone())),
            Arc::new(Agent("first", self.0.clone())),
        ]
    }
}

struct Agent(&'static str, mpsc::Sender<CancelToken>);

impl AgentProvider for Agent {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(AgentProviderId::from_static(self.0), self.0, "A").with_capabilities(
            AgentCapabilities::new()
                .with_rollback(true)
                .with_version_pinning(true)
                .with_sign_out(true),
        )
    }

    fn status(&self, _: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        Ok(
            AgentStatus::new(InstallStatus::installed("1"), AuthStatus::signed_out([]))
                .with_model(SelectChoice::new(self.0, "Model"))
                .with_effort(SelectChoice::new("low", "Low")),
        )
    }

    fn settings_schema(&self, _: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("setup", self.0).with_item(SettingAction::new("check", "Check")),
        ))
    }

    fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        action: &str,
        values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        assert_eq!(action, "check");
        ctx.secrets().get_picked(values["ref"].as_str().unwrap())?;
        Ok(SettingActionOutcome::RefreshStatus)
    }

    fn install_or_update(
        &self,
        _: &ModuleContext,
        request: InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<InstallStatus, ModuleError> {
        self.1.send(cancel.clone()).unwrap();
        progress.report(ProgressReport::steps("install", 1, 2));
        progress.report(ProgressReport::steps("install", 2, 2));
        let InstallRequest::InstallVersion { version } = request else {
            return Err(ModuleError::unsupported("check"));
        };
        Ok(InstallStatus::installed(version))
    }

    fn pin_version(
        &self,
        _: &ModuleContext,
        version: Option<String>,
    ) -> Result<InstallStatus, ModuleError> {
        Ok(InstallStatus::installed(
            version.unwrap_or_else(|| "latest".into()),
        ))
    }

    fn rollback_version(&self, _: &ModuleContext) -> Result<InstallStatus, ModuleError> {
        Ok(InstallStatus::installed("previous"))
    }

    fn sign_in(
        &self,
        _: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        self.1.send(cancel.clone()).unwrap();
        assert_eq!(request.method_id, "key");
        assert_eq!(request.timeout(), Duration::from_secs(45));
        assert_eq!(request.secret_input, Some("fake-key".into()));
        events.emit(AuthEvent::open_url("https://example.com/login"));
        events.emit(AuthEvent::Status {
            message: "waiting".into(),
        });
        Ok(AuthStatus::signed_in())
    }

    fn sign_out(&self, _: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        Ok(AuthStatus::signed_out([]))
    }

    fn forget_secrets(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        ctx.secrets().delete(self.0)
    }

    fn open_session(
        &self,
        _: &ModuleContext,
        _: SessionStartRequest,
        _: Arc<dyn AgentSessionCallbacks>,
        _: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        unreachable!()
    }
}

#[test]
fn provider_setup_routes_by_registered_id_and_scopes_credential_access() {
    let (tx, _tokens) = mpsc::channel();
    let (send, calls) = mpsc::channel();
    let host = connect_module(Agents(tx), move |_, method, params, _| {
        send.send((method.to_owned(), params)).unwrap();
        Ok(Value::Null)
    });
    let call = |method, params| {
        host.call(method, params, &CancelToken::new(), WAIT)
            .unwrap()
    };
    let status = call("agent.status", json!({"id":"second"}));
    assert_eq!(status["available_models"][0]["value"], "second");
    assert_eq!(status["available_efforts"][0]["value"], "low");
    let first = json!({"id":"first"});
    let schema = call("agent.settings_schema", first.clone());
    assert_eq!(schema["sections"][0]["title"], "first");
    let args = json!({"id":"first","action_id":"check","values":{"ref":"token"},"pick_context":19});
    assert_eq!(
        call("agent.invoke_setting_action", args),
        json!("refresh_status")
    );
    assert_eq!(
        calls.recv_timeout(WAIT).unwrap(),
        (
            "host.secrets.get_picked".into(),
            json!({"reference":"token","context":19})
        )
    );
    for (version, expected) in [(json!("2"), "2"), (Value::Null, "latest")] {
        let args = json!({"id":"first","version":version});
        assert_eq!(
            call("agent.pin_version", args),
            json!(InstallStatus::installed(expected))
        );
    }
    assert_eq!(
        call("agent.rollback_version", first.clone()),
        json!(InstallStatus::installed("previous"))
    );
    assert_eq!(
        call("agent.sign_out", first.clone()),
        json!(AuthStatus::signed_out([]))
    );
    assert_eq!(call("agent.forget_secrets", first), Value::Null);
    assert_eq!(
        calls.recv_timeout(WAIT).unwrap(),
        ("host.secrets.delete".into(), json!({"name":"first"}))
    );
}

fn sign_in() -> Value {
    let request = SignInRequest::new("key")
        .with_timeout_secs(45)
        .with_secret_input("fake-key");
    json!({"id":"first","request":request,"events":7})
}

fn install() -> Value {
    json!({"id":"second","request":{"request":"install_version","version":"2"},"progress":9})
}

#[test]
fn setup_callbacks_preserve_order_and_typed_failures() {
    let (tx, _tokens) = mpsc::channel();
    let (send, calls) = mpsc::channel();
    let host = connect_module(Agents(tx), move |_, method, params, _| {
        send.send((method.to_owned(), params)).unwrap();
        Ok(Value::Null)
    });
    let call = |method, params| host.call(method, params, &CancelToken::new(), WAIT);
    assert_eq!(
        call("agent.sign_in", sign_in()),
        Ok(json!(AuthStatus::signed_in()))
    );
    for event in [
        AuthEvent::open_url("https://example.com/login"),
        AuthEvent::Status {
            message: "waiting".into(),
        },
    ] {
        assert_eq!(
            calls.recv_timeout(WAIT).unwrap(),
            ("callback.sign_in".into(), json!({"handle":7,"value":event}))
        );
    }

    assert_eq!(
        call("agent.install_or_update", install()),
        Ok(json!(InstallStatus::installed("2")))
    );
    for step in [1, 2] {
        let report = ProgressReport::steps("install", step, 2);
        assert_eq!(
            calls.recv_timeout(WAIT).unwrap(),
            (
                "callback.progress".into(),
                json!({"handle":9,"value":report})
            )
        );
    }
    let args = json!({"id":"first","progress":10,"request":InstallRequest::CheckForUpdate});
    let error = call("agent.install_or_update", args).unwrap_err();
    assert_eq!(error.decode(), Some(ModuleError::unsupported("check")));
}

#[test]
fn cancellation_and_bad_acknowledgements_stop_only_their_provider_call() {
    let (tx, tokens) = mpsc::channel();
    let (send, calls) = mpsc::channel();
    let host = connect_module(Agents(tx), move |_, method, _, cancel| {
        send.send(cancel.clone()).unwrap();
        if method == "callback.sign_in" {
            assert!(cancel.wait_timeout(WAIT));
        }
        Ok(json!(true))
    });
    let stop = CancelToken::new();
    thread::scope(|scope| {
        let signing_in = scope.spawn(|| host.call("agent.sign_in", sign_in(), &stop, WAIT));
        let callback = calls.recv_timeout(WAIT).unwrap();
        let sign_in_token = tokens.recv_timeout(WAIT).unwrap();
        assert_eq!(
            host.call(
                "agent.install_or_update",
                install(),
                &CancelToken::new(),
                WAIT
            ),
            Err(RpcError::protocol())
        );
        assert!(tokens.recv_timeout(WAIT).unwrap().is_cancelled());
        assert_eq!(calls.try_iter().count(), 1);
        assert!(!sign_in_token.is_cancelled());
        stop.cancel();
        assert_eq!(signing_in.join().unwrap(), Err(RpcError::cancelled()));
        assert!(sign_in_token.wait_timeout(WAIT));
        assert!(callback.wait_timeout(WAIT));
    });
}

#[test]
fn invalid_setup_calls_never_reach_providers() {
    let (tx, tokens) = mpsc::channel();
    let host = connect_module(Agents(tx), |_, _, _, _| Err(RpcError::unknown()));
    let bad = |method, params| {
        assert_eq!(
            host.call(method, params, &CancelToken::new(), WAIT),
            Err(RpcError::invalid()),
            "{method}"
        );
    };
    bad("agent.status", json!({"id":"missing"}));
    bad("agent.forget_secrets", json!({}));
    bad("agent.pin_version", json!({"id":"first"}));
    bad("agent.pin_version", json!({"id":"first","version":1}));
    bad(
        "agent.invoke_setting_action",
        json!({"id":"first","action_id":"check","values":[]}),
    );
    bad(
        "agent.invoke_setting_action",
        json!({"id":"first","values":{}}),
    );
    bad(
        "agent.sign_in",
        json!({"id":"first","events":1,"request":["key"]}),
    );
    let mut malformed = sign_in();
    malformed["request"]["secret_input"] = json!({"value":"fake-key"});
    bad("agent.sign_in", malformed);
    bad(
        "agent.install_or_update",
        json!({"id":"first","progress":1,"request":{"request":"install_version"}}),
    );
    for handle in [json!(0), json!(MAX_ID + 1), json!("1"), Value::Null] {
        let mut login = sign_in();
        login["events"] = handle.clone();
        bad("agent.sign_in", login);
        let mut update = install();
        update["progress"] = handle;
        bad("agent.install_or_update", update);
    }
    assert!(tokens.try_recv().is_err());
}
