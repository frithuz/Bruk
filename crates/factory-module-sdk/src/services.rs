//! Host services for one native connection. Keep the peer on the context so
//! retained services cannot follow the module into a later connection.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use factory_module_api::{
    CancelToken, HostServices, ModuleError, ViewId,
    secret::{SecretEnv, SecretString},
    services::{
        DiffSnapshot, EnvironmentService, LogLevel, LogService, Notification, NotificationService,
        ProjectSnapshot, RunSnapshot, SecretsService, SessionEnvToken, SettingsScope,
        SettingsStore, StepOutput, StepSnapshot, StorageError, StorageService, UiRefreshService,
        WorkspaceReadService,
    },
    settings::SettingsMap,
};
use factory_module_protocol::{Peer, RpcError};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

const SERVICE_TIMEOUT: Duration = Duration::from_secs(10);
// The Keychain can wait for the user's answer.
const SECRET_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) fn install(
    peer: &Peer,
    services: HostServices,
    pick_context: Option<u64>,
) -> HostServices {
    install_scoped(peer, services, pick_context, false)
}

pub(super) fn install_scoped(
    peer: &Peer,
    services: HostServices,
    pick_context: Option<u64>,
    account: bool,
) -> HostServices {
    let remote = Arc::new(Remote {
        peer: peer.clone(),
        pick_context,
        account,
    });
    services
        .with_storage(remote.clone())
        .with_environment(remote.clone())
        .with_settings(remote.clone())
        .with_secrets(remote.clone())
        .with_log(remote.clone())
        .with_notifications(remote.clone())
        .with_workspace(remote.clone())
        .with_ui_refresh(remote)
}

struct Remote {
    peer: Peer,
    pick_context: Option<u64>,
    account: bool,
}

impl Remote {
    fn scoped(&self, method: &str, mut params: Value) -> Value {
        if self.account
            && (method.starts_with("host.settings.") || method.starts_with("host.secrets."))
        {
            params["context"] = json!(self.pick_context);
        }
        params
    }

    fn storage<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, StorageError> {
        self.peer
            .request(
                method,
                self.scoped(method, params),
                &CancelToken::new(),
                SERVICE_TIMEOUT,
            )
            .map_err(|error| {
                error.decode().unwrap_or_else(|| {
                    if error.code == RpcError::protocol().code {
                        StorageError::Corrupt {
                            message: error.to_string(),
                        }
                    } else {
                        StorageError::Io {
                            message: error.to_string(),
                        }
                    }
                })
            })
    }

    fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, ModuleError> {
        let timeout = if method.starts_with("host.secrets.") {
            SECRET_TIMEOUT
        } else {
            SERVICE_TIMEOUT
        };
        self.peer
            .call(
                method,
                self.scoped(method, params),
                &CancelToken::new(),
                timeout,
            )
            .and_then(|result| {
                // Serde accepts positional arrays for structs. A workspace
                // snapshot must be an object or null, even for an empty diff.
                if result.is_array() {
                    return Err(RpcError::protocol());
                }
                serde_json::from_value(result).map_err(|_| RpcError::protocol())
            })
            .map_err(|error| {
                if error.code == RpcError::cancelled().code {
                    return ModuleError::Cancelled;
                }
                error
                    .decode()
                    .unwrap_or_else(|| ModuleError::other(error.to_string()))
            })
    }
}

impl EnvironmentService for Remote {
    fn project_plain_vars(
        &self,
        token: &SessionEnvToken,
    ) -> Result<BTreeMap<String, String>, ModuleError> {
        self.call(
            "host.environment.project_plain_vars",
            json!({"token":token}),
        )
    }

    fn agent_env(&self, token: &SessionEnvToken) -> Result<SecretEnv, ModuleError> {
        self.call("host.environment.agent_env", json!({"token":token}))
    }
}

impl StorageService for Remote {
    fn data_dir(&self) -> Result<PathBuf, StorageError> {
        self.storage("host.storage.data_dir", json!({}))
    }

    fn cache_dir(&self) -> Result<PathBuf, StorageError> {
        self.storage("host.storage.cache_dir", json!({}))
    }

    fn create_temp_dir(&self, prefix: &str) -> Result<PathBuf, StorageError> {
        self.storage("host.storage.create_temp_dir", json!({ "prefix": prefix }))
    }
}

impl SettingsStore for Remote {
    fn load(&self, scope: SettingsScope) -> Result<SettingsMap, StorageError> {
        self.storage("host.settings.load", json!({ "scope": scope }))
    }

    fn save(&self, scope: SettingsScope, values: &SettingsMap) -> Result<(), StorageError> {
        self.storage(
            "host.settings.save",
            json!({ "scope": scope, "values": values }),
        )
    }
}

impl SecretsService for Remote {
    fn get(&self, name: &str) -> Result<Option<SecretString>, ModuleError> {
        self.call("host.secrets.get", json!({ "name": name }))
    }

    fn set(&self, name: &str, label: &str, value: &SecretString) -> Result<(), ModuleError> {
        self.call(
            "host.secrets.set",
            json!({ "name": name, "label": label, "value": value }),
        )
    }

    fn delete(&self, name: &str) -> Result<(), ModuleError> {
        self.call("host.secrets.delete", json!({ "name": name }))
    }

    fn get_picked(&self, reference: &str) -> Result<Option<SecretString>, ModuleError> {
        let mut params = json!({ "reference": reference });
        if let Some(context) = self.pick_context {
            params["context"] = context.into();
        }
        self.call("host.secrets.get_picked", params)
    }
}

impl LogService for Remote {
    fn log(&self, level: LogLevel, target: &str, message: &str) {
        // Logging is best effort. Never log a failed request back to the host.
        let _ = self.call::<()>(
            "host.log.log",
            json!({ "level": level, "target": target, "message": message }),
        );
    }
}

impl NotificationService for Remote {
    fn notify(&self, notification: Notification) -> Result<(), ModuleError> {
        self.call(
            "host.notifications.notify",
            json!({ "notification": notification }),
        )
    }

    fn clear(&self, dedupe_key: &str) -> Result<(), ModuleError> {
        self.call(
            "host.notifications.clear",
            json!({ "dedupe_key": dedupe_key }),
        )
    }
}

impl WorkspaceReadService for Remote {
    fn selected_project(&self) -> Result<Option<ProjectSnapshot>, ModuleError> {
        self.call("host.workspace.selected_project", json!({}))
    }

    fn active_run(&self) -> Result<Option<RunSnapshot>, ModuleError> {
        self.call("host.workspace.active_run", json!({}))
    }

    fn selected_step(&self) -> Result<Option<StepSnapshot>, ModuleError> {
        self.call("host.workspace.selected_step", json!({}))
    }

    fn step_output(&self, step: usize) -> Result<Option<StepOutput>, ModuleError> {
        self.call("host.workspace.step_output", json!({ "step": step }))
    }

    fn run_diff(&self) -> Result<Option<DiffSnapshot>, ModuleError> {
        self.call("host.workspace.run_diff", json!({}))
    }
}

impl UiRefreshService for Remote {
    fn refresh_view(&self, view: &ViewId) -> Result<(), ModuleError> {
        self.call("host.ui_refresh.refresh_view", json!({ "view": view }))
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    fn connect(
        reply: impl Fn(&str, Value) -> Result<Value, RpcError> + Send + Sync + 'static,
    ) -> (Peer, Peer) {
        let (host_in, module_out) = io::pipe().unwrap();
        let (module_in, host_out) = io::pipe().unwrap();
        let host = Peer::start(host_in, host_out, move |_, method, params, _| {
            reply(method, params)
        });
        let module = Peer::start(module_in, module_out, |_, _, _, _| Err(RpcError::unknown()));
        (host, module)
    }

    #[test]
    fn session_environment_reads_forward_only_the_token() {
        let (_host, peer) = connect(|method, params| {
            assert_eq!(params, json!({"token":"opaque"}));
            match method {
                "host.environment.project_plain_vars" => Ok(json!({"region":"eu"})),
                "host.environment.agent_env" => Ok(json!({"secret":"fixture"})),
                _ => Err(RpcError::unknown()),
            }
        });
        let services = install(&peer, HostServices::unavailable(), None);
        let token = SessionEnvToken::new("opaque");
        assert_eq!(
            services.environment().project_plain_vars(&token).unwrap()["region"],
            "eu"
        );
        let secrets = services.environment().agent_env(&token).unwrap();
        assert_eq!(secrets.get("secret"), Some("fixture"));
        assert!(!format!("{secrets:?} {token:?}").contains("fixture"));
        assert!(!format!("{token:?}").contains("opaque"));
    }

    #[test]
    fn malformed_replies_are_errors_and_never_become_diagnostics() {
        let (_host, peer) = connect(|method, _| match method {
            "host.storage.data_dir" | "host.secrets.get" => {
                Ok(json!({"unexpected": "private-value"}))
            }
            "host.settings.load" | "host.workspace.selected_step" => Ok(json!("private-value")),
            "host.workspace.run_diff" => Ok(json!([])),
            "host.notifications.clear" => Ok(json!(true)),
            "host.ui_refresh.refresh_view" => Err(RpcError::new(-32603, "private-value")),
            _ => Err(RpcError::unknown()),
        });
        let services = install(&peer, HostServices::unavailable(), None);
        for error in [
            services.storage().data_dir().unwrap_err(),
            services.settings().load(SettingsScope::Global).unwrap_err(),
        ] {
            assert!(matches!(error, StorageError::Corrupt { .. }));
            assert!(!error.to_string().contains("private-value"));
        }
        for error in [
            services.secrets().get("token").unwrap_err(),
            services.workspace().selected_step().unwrap_err(),
            services.workspace().run_diff().unwrap_err(),
            services.notifications().clear("test").unwrap_err(),
            services
                .ui_refresh()
                .refresh_view(&ViewId::from_static("view"))
                .unwrap_err(),
        ] {
            assert!(matches!(error, ModuleError::Other { .. }));
            assert!(!error.to_string().contains("private-value"));
        }
    }

    #[test]
    fn a_pick_context_is_sent_only_on_that_contexts_picked_lookups() {
        let (_host, peer) = connect(|method, params| match method {
            "host.secrets.get_picked" if params == json!({"reference": "token", "context": 12}) => {
                Ok(json!("chosen"))
            }
            "host.secrets.get_picked" if params == json!({"reference": "token"}) => {
                Err(RpcError::typed(&ModuleError::denied("pick required")))
            }
            "host.secrets.get" if params == json!({"name": "token"}) => Ok(Value::Null),
            _ => Err(RpcError::invalid()),
        });
        let global = install(&peer, HostServices::unavailable(), None);
        let scoped = install(&peer, global.clone(), Some(12));
        assert_eq!(
            scoped.secrets().get_picked("token"),
            Ok(Some("chosen".into()))
        );
        assert_eq!(scoped.secrets().get("token"), Ok(None));
        assert_eq!(
            global.secrets().get_picked("token"),
            Err(ModuleError::denied("pick required"))
        );
    }
}
