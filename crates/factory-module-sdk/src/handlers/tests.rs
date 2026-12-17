mod agents;
mod artifacts;
mod issues;
mod provider;
mod sessions;
mod steps;
mod verification;

use std::{io, sync::mpsc, thread, time::Duration};

use factory_module_api::{
    CommandId, HostInfo, ModuleId, ModuleManifest, ViewId,
    commands::{CommandContribution, CommandOutcome, CommandRequest, CommandSource},
    settings::{SettingActionOutcome, SettingsSchema},
    views::{Button, ViewAction, ViewActionOutcome, ViewContribution, ViewDocument, ViewRequest},
};
use factory_module_protocol::{Hello, Init};
use serde_json::json;

use super::*;
use crate::Session;

const WAIT: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct Window(mpsc::Sender<CancelToken>);

impl Module for Window {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("test.window"), "Window", "1")
            .with_settings_pane()
            .with_command(CommandContribution::new(
                CommandId::from_static("wait"),
                "Wait",
            ))
            .with_command(CommandContribution::new(
                CommandId::from_static("name"),
                "Name",
            ))
            .with_view(ViewContribution::new(ViewId::from_static("stats"), "Stats"))
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        Some(Arc::new(self.clone()))
    }

    fn command_handler(&self) -> Option<Arc<dyn CommandHandler>> {
        Some(Arc::new(self.clone()))
    }

    fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
        Some(Arc::new(self.clone()))
    }
}

impl ModuleSettingsHandler for Window {
    fn settings_schema(&self, _: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new())
    }

    fn invoke_private_action(
        &self,
        _: &ModuleContext,
        action_id: &str,
        values: &SettingsMap,
        input: factory_module_api::secret::SecretString,
    ) -> Result<SettingActionOutcome, ModuleError> {
        self.0.send(CancelToken::new()).unwrap();
        if action_id == "login"
            && values.len() == 1
            && values["account"] == "work"
            && input.expose() == "dev"
        {
            Ok(SettingActionOutcome::RefreshSchema)
        } else {
            Err(ModuleError::other(format!(
                "bad credential {}",
                input.expose()
            )))
        }
    }

    fn invoke_setting_action(
        &self,
        _: &ModuleContext,
        action_id: &str,
        values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        if action_id == "apply" && values["mode"] == "fast" {
            Ok(SettingActionOutcome::RefreshSchema)
        } else {
            Err(ModuleError::other("private diagnostic"))
        }
    }
}

impl CommandHandler for Window {
    fn run_command(
        &self,
        ctx: &ModuleContext,
        request: CommandRequest,
        cancel: &CancelToken,
    ) -> Result<CommandOutcome, ModuleError> {
        if request.command.as_str() == "wait" {
            self.0.send(cancel.clone()).unwrap();
            cancel.wait_timeout(WAIT);
            return Err(ModuleError::Cancelled);
        }
        assert_eq!(request.source, CommandSource::Toolbar);
        ctx.secrets().get_picked("token")?;
        Ok(CommandOutcome::done().with_message(request.context.project.unwrap().name))
    }
}

impl ViewProvider for Window {
    fn render_view(
        &self,
        _: &ModuleContext,
        request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        Ok(ViewDocument::new().with_node(Button::new("update", request.view.as_str())))
    }

    fn on_view_action(
        &self,
        _: &ModuleContext,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        Ok(ViewActionOutcome::refresh().with_message(action.action_id))
    }
}

fn connect() -> (Peer, mpsc::Receiver<CancelToken>) {
    let (tx, rx) = mpsc::channel();
    let host = connect_module(Window(tx), |_, method, params, _| {
        assert_eq!(method, "host.secrets.get_picked");
        assert_eq!(params, json!({"reference":"token","context":15}));
        Ok(Value::Null)
    });
    (host, rx)
}

fn connect_module(
    module: impl Module + 'static,
    handler: impl Fn(&Peer, &str, Value, &CancelToken) -> Reply + Send + Sync + 'static,
) -> Peer {
    connect_session(Session::new(module, &[], &[]), Offer::default(), handler).0
}

fn connect_session(
    session: Session,
    offer: Offer,
    handler: impl Fn(&Peer, &str, Value, &CancelToken) -> Reply + Send + Sync + 'static,
) -> (Peer, Registration) {
    let (host_in, module_out) = io::pipe().unwrap();
    let (module_in, host_out) = io::pipe().unwrap();
    thread::spawn(move || session.serve(module_in, module_out));
    let host = Peer::start(host_in, host_out, handler);
    let hello: Hello = host
        .request("module.hello", json!(offer), &CancelToken::new(), WAIT)
        .unwrap();
    let init = Init {
        selected: offer.negotiate(&hello).unwrap(),
        host: HostInfo::new("1"),
    };
    let registration = host
        .request("module.init", json!(init), &CancelToken::new(), WAIT)
        .unwrap();
    (host, registration)
}

#[test]
fn private_submissions_keep_the_input_separate_and_discard_private_errors() {
    let (host, calls) = connect();
    let submit = |params| {
        host.call(
            "settings.invoke_private_action",
            params,
            &CancelToken::new(),
            WAIT,
        )
    };
    let mut params = json!({"action_id":"login","values":{"account":"work"},"input":"dev"});
    assert_eq!(submit(params.clone()), Ok(json!("refresh_schema")));
    calls.recv_timeout(WAIT).unwrap();
    params["input"] = json!("pin");
    let error = submit(params.clone()).unwrap_err();
    calls.recv_timeout(WAIT).unwrap();
    assert!(error.data.is_none());
    assert!(!error.message.contains("pin"));
    params["pick_context"] = json!(15);
    assert_eq!(submit(params), Err(RpcError::invalid()));
    assert!(calls.try_recv().is_err());
}

#[test]
fn settings_and_popover_actions_return_api_values_and_typed_errors() {
    let (host, _) = connect();
    let call = |method, params| host.call(method, params, &CancelToken::new(), WAIT);
    assert_eq!(
        call("settings.settings_schema", json!({})),
        Ok(json!(SettingsSchema::new()))
    );
    assert_eq!(
        call("settings.validate_settings", json!({"values":{}})),
        Ok(json!([]))
    );
    let method = "settings.invoke_setting_action";
    let args = json!({"action_id":"apply", "values":{"mode":"fast"}});
    assert_eq!(call(method, args), Ok(json!("refresh_schema")));
    let err = call(method, json!({"action_id":"fail","values":{}})).unwrap_err();
    assert_eq!(err.decode(), Some(ModuleError::other("private diagnostic")));
    assert!(!format!("{err:?}").contains("private diagnostic"));

    let document = ViewDocument::new().with_node(Button::new("update", "stats"));
    assert_eq!(
        call("view.render_view", json!({"request":{"view":"stats"}})),
        Ok(json!(document))
    );
    let action = json!({"view_id":"stats","action_id":"update","value":{"kind":"press"}});
    assert_eq!(
        call("view.on_view_action", json!({"request":action})),
        Ok(json!(ViewActionOutcome::refresh().with_message("update")))
    );
}

#[test]
fn unregistered_methods_are_unknown_even_if_the_arguments_are_missing() {
    let module = Window(mpsc::channel().0);
    let (mut handlers, _) = Handlers::collect(&module, &Offer::default()).unwrap();
    handlers.settings = None;
    handlers.commands = None;
    handlers.views = None;
    let ctx = ModuleContext::new(
        module.manifest().id,
        HostInfo::new("1"),
        crate::HostServices::unavailable(),
    );
    let peer = Peer::start(io::empty(), io::sink(), |_, _, _, _| {
        Err(RpcError::unknown())
    });
    for method in [
        "settings.settings_schema",
        "settings.validate_settings",
        "settings.invoke_setting_action",
        "command.run_command",
        "view.render_view",
        "view.on_view_action",
        "agent.status",
        "agent.open_session",
        "session.prompt",
        "issues.list_issues",
        "step.settings_schema",
        "step.execute",
    ] {
        assert_eq!(
            handlers.dispatch(&ctx, &peer, method, json!({}), &CancelToken::new()),
            Err(RpcError::unknown()),
            "{method}"
        );
    }
}

#[test]
fn malformed_window_arguments_are_rejected_before_dispatch() {
    let (host, _) = connect();
    for (method, params) in [
        ("settings.validate_settings", json!({"values":null})),
        ("settings.invoke_setting_action", json!({"values":{}})),
        (
            "settings.invoke_setting_action",
            json!({"action_id":"apply"}),
        ),
        ("view.render_view", json!({"request":["stats",{}]})),
        ("view.on_view_action", json!({"request":{}})),
        (
            "command.run_command",
            json!({"request":{"command":"wait","source":"menu","context":[]}}),
        ),
        (
            "command.run_command",
            json!({"request":{"command":"wait","source":"menu"},"pick_context":0}),
        ),
    ] {
        assert_eq!(
            host.call(method, params, &CancelToken::new(), WAIT),
            Err(RpcError::invalid()),
            "{method}"
        );
    }
}

#[test]
fn commands_run_concurrently_with_independent_selection_and_cancellation() {
    let (host, tokens) = connect();
    let stop = CancelToken::new();
    thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            let params = json!({"request":{"command":"wait","source":"menu"}});
            host.call("command.run_command", params, &stop, WAIT)
        });
        let token = tokens.recv_timeout(WAIT).unwrap();
        let args = json!({"pick_context":15,"request":{
            "command":"name","source":"toolbar","context":{"project":{"id":7,"name":"Selected"}}
        }});
        assert_eq!(
            host.call("command.run_command", args, &CancelToken::new(), WAIT),
            Ok(json!({"message":"Selected"}))
        );
        assert!(!token.is_cancelled());
        stop.cancel();
        assert_eq!(waiting.join().unwrap(), Err(RpcError::cancelled()));
        assert!(token.wait_timeout(WAIT));
    });
}
