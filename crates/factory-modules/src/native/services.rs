//! Dispatch host calls through the connection's existing, gated services.
//! An invocation's project binding, if any, has already been resolved by the host.

use factory_module_api::{
    ModuleContext, ViewId,
    secret::SecretString,
    services::{LogLevel, Notification, SessionEnvToken, SettingsScope},
    settings::SettingsMap,
};
use factory_module_protocol::RpcError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

// Decode all named arguments before touching a service, including checking
// that a call without arguments really has empty params. Never report the
// decoder's error text: it can include a credential supplied by the caller.
macro_rules! args {
    ($params:ident $(, $name:ident: $ty:ty)*) => {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            $($name: $ty,)*
        }
        let Args { $($name,)* } = serde_json::from_value($params).map_err(|_| RpcError::invalid())?;
    };
}

fn reply(result: Result<impl Serialize, impl Serialize>) -> Result<Value, RpcError> {
    let value = result.map_err(|error| RpcError::typed(&error))?;
    serde_json::to_value(value).map_err(|_| RpcError::protocol())
}

pub(super) fn dispatch(
    ctx: &ModuleContext,
    method: &str,
    params: Value,
) -> Result<Value, RpcError> {
    // Serde also accepts positional arrays for structs and an object for
    // a unit variant. These arguments have a single JSON form on the wire.
    let valid_shape = match method {
        "host.settings.load" | "host.settings.save" => params["scope"].is_object(),
        "host.notifications.notify" => params["notification"].is_object(),
        "host.log.log" => params["level"].is_string(),
        _ => params.is_object(),
    };
    if !valid_shape {
        return Err(RpcError::invalid());
    }
    match method {
        "host.environment.project_plain_vars" => {
            args!(params,token:SessionEnvToken);
            reply(ctx.environment().project_plain_vars(&token))
        }
        "host.environment.agent_env" => {
            args!(params,token:SessionEnvToken);
            reply(ctx.environment().agent_env(&token))
        }
        "host.storage.data_dir" => {
            args!(params);
            reply(ctx.storage().data_dir())
        }
        "host.storage.cache_dir" => {
            args!(params);
            reply(ctx.storage().cache_dir())
        }
        "host.storage.create_temp_dir" => {
            args!(params, prefix: String);
            reply(ctx.storage().create_temp_dir(&prefix))
        }
        "host.settings.load" => {
            args!(params, scope: SettingsScope);
            reply(ctx.settings().load(scope))
        }
        "host.settings.save" => {
            args!(params, scope: SettingsScope, values: SettingsMap);
            reply(ctx.settings().save(scope, &values))
        }
        "host.secrets.get" => {
            args!(params, name: String);
            reply(ctx.secrets().get(&name))
        }
        "host.secrets.set" => {
            args!(params, name: String, label: String, value: SecretString);
            reply(ctx.secrets().set(&name, &label, &value))
        }
        "host.secrets.delete" => {
            args!(params, name: String);
            reply(ctx.secrets().delete(&name))
        }
        "host.secrets.get_picked" => {
            args!(params, reference: String);
            reply(ctx.secrets().get_picked(&reference))
        }
        "host.log.log" => {
            args!(params, level: LogLevel, target: String, message: String);
            ctx.log().log(level, &target, &message);
            Ok(Value::Null)
        }
        "host.notifications.notify" => {
            args!(params, notification: Notification);
            reply(ctx.notifications().notify(notification))
        }
        "host.notifications.clear" => {
            args!(params, dedupe_key: String);
            reply(ctx.notifications().clear(&dedupe_key))
        }
        "host.workspace.selected_project" => {
            args!(params);
            reply(ctx.workspace().selected_project())
        }
        "host.workspace.active_run" => {
            args!(params);
            reply(ctx.workspace().active_run())
        }
        "host.workspace.selected_step" => {
            args!(params);
            reply(ctx.workspace().selected_step())
        }
        "host.workspace.step_output" => {
            args!(params, step: usize);
            reply(ctx.workspace().step_output(step))
        }
        "host.workspace.run_diff" => {
            args!(params);
            reply(ctx.workspace().run_diff())
        }
        "host.ui_refresh.refresh_view" => {
            args!(params, view: ViewId);
            reply(ctx.ui_refresh().refresh_view(&view))
        }
        _ => Err(RpcError::unknown()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{ModuleHost, ModuleHostConfig};
    use factory_module_api::{
        Capability, HostInfo, HostServices, Module, ModuleError, ModuleId, ModuleManifest,
        services::StorageError,
    };
    use serde_json::json;

    #[test]
    fn invalid_params_are_rejected_without_echoing_caller_data() {
        let ctx = ModuleContext::new(
            ModuleId::from_static("acme.test"),
            HostInfo::new("1"),
            HostServices::unavailable(),
        );
        for (method, params) in [
            ("host.storage.data_dir", json!({"module_id": "other"})),
            ("host.storage.create_temp_dir", json!({"prefix": false})),
            ("host.settings.load", json!({"scope": {"scope": "project"}})),
            ("host.settings.load", json!({"scope": ["project", 2]})),
            (
                "host.notifications.notify",
                json!({"notification": ["key", "title", "body"]}),
            ),
            (
                "host.settings.save",
                json!({"scope": {"scope": "global"}, "values": []}),
            ),
            (
                "host.secrets.set",
                json!({"name": "key", "value": "private-value"}),
            ),
            (
                "host.secrets.get_picked",
                json!({"reference": "key", "project_id": 1}),
            ),
            (
                "host.log.log",
                json!({"level": "private-value", "target": "test", "message": ""}),
            ),
            (
                "host.notifications.notify",
                json!({"notification": {"title": "private-value"}}),
            ),
            (
                "host.log.log",
                json!({"level": {"info": null}, "target": "test", "message": ""}),
            ),
            ("host.workspace.step_output", json!({"step": -1})),
            (
                "host.ui_refresh.refresh_view",
                json!({"view": "invalid/id"}),
            ),
        ] {
            assert_eq!(
                dispatch(&ctx, method, params),
                Err(RpcError::invalid()),
                "{method}"
            );
        }
        assert_eq!(
            dispatch(&ctx, "host.settings.reset", json!({})),
            Err(RpcError::unknown())
        );
    }

    #[test]
    fn the_host_checks_capabilities_picks_and_views_and_preserves_typed_errors() {
        struct Probe;
        impl Module for Probe {
            fn manifest(&self) -> ModuleManifest {
                ModuleManifest::new(ModuleId::from_static("acme.test"), "Test", "1")
                    .with_capability(Capability::Secrets)
                    .with_capability(Capability::Settings)
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let host = ModuleHost::start(ModuleHostConfig::new(temp.path()), vec![Arc::new(Probe)]);
        let entry = host.entry("acme.test").unwrap();
        let call = |method, params| dispatch(&entry.ctx, method, params);

        let error = call("host.storage.data_dir", json!({})).unwrap_err();
        assert!(matches!(error.decode(), Some(StorageError::Denied { .. })));
        let saved = call(
            "host.settings.save",
            json!({
                "scope": {"scope": "global"}, "values": {"token": "unpicked"}
            }),
        );
        assert_eq!(saved, Ok(Value::Null));
        for (method, params) in [
            ("host.secrets.get_picked", json!({"reference": "unpicked"})),
            ("host.workspace.active_run", json!({})),
            ("host.notifications.clear", json!({"dedupe_key": "key"})),
        ] {
            let error = call(method, params).unwrap_err();
            assert!(
                matches!(error.decode(), Some(ModuleError::Denied { .. })),
                "{method}"
            );
        }
        let error = call("host.ui_refresh.refresh_view", json!({"view": "other"})).unwrap_err();
        assert!(matches!(
            error.decode(),
            Some(ModuleError::InvalidInput { .. })
        ));
    }
}
