//! Services the host offers modules, through [`ModuleContext`](crate::ModuleContext).
//!
//! Modules reach the machine only through these: they don't start processes, open network
//! connections, read the Keychain or open Bruk's database themselves, and keep their own secrets
//! through [`SecretsService`]. Each service checks the module's [`Capability`](crate::Capability)s
//! and refuses calls they don't cover.

mod environment;
mod http;
mod log;
mod notification;
mod process;
mod secrets;
mod settings;
mod storage;

use std::{collections::BTreeMap, path::PathBuf};

pub use environment::{EnvironmentService, SessionEnvToken};
pub use http::{
    Checksum, DEFAULT_MAX_RESPONSE_BYTES, DownloadOutcome, DownloadRequest, HttpError, HttpMethod,
    HttpRequest, HttpResponse, HttpService,
};
pub use log::{LogLevel, LogService};
pub use notification::{ActionTarget, Notification, NotificationAction, NotificationService};
pub use process::{
    MINIMAL_ENV_VARS, PipedProcess, ProcessEnvMode, ProcessError, ProcessExit, ProcessOutput,
    ProcessService, ProcessSpec,
};
pub use secrets::{MAX_SECRET_NAME_LEN, SecretsService, check_secret_name};
pub use settings::{SettingsScope, SettingsStore};
pub use storage::{StorageError, StorageService};

use crate::{
    CancelToken, ModuleError, ProgressSink,
    secret::{SecretEnv, SecretString},
    settings::SettingsMap,
};

/// Stands in for a service the host doesn't offer: every call is refused and log lines are
/// dropped. [`HostServices::unavailable`](crate::HostServices::unavailable) starts from it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unavailable;

fn unavailable(service: &str) -> String {
    format!("the {service} service isn't available to this module")
}

impl ProcessService for Unavailable {
    fn run(
        &self,
        _spec: ProcessSpec,
        _cancel: &CancelToken,
    ) -> Result<ProcessOutput, ProcessError> {
        Err(ProcessError::Denied {
            reason: unavailable("process"),
        })
    }

    fn spawn_piped(
        &self,
        _spec: ProcessSpec,
        _cancel: &CancelToken,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        Err(ProcessError::Denied {
            reason: unavailable("process"),
        })
    }

    fn login_shell_path(&self) -> Result<Vec<PathBuf>, ProcessError> {
        Err(ProcessError::Denied {
            reason: unavailable("process"),
        })
    }
}

impl StorageService for Unavailable {
    fn data_dir(&self) -> Result<PathBuf, StorageError> {
        Err(StorageError::Denied {
            reason: unavailable("storage"),
        })
    }

    fn cache_dir(&self) -> Result<PathBuf, StorageError> {
        Err(StorageError::Denied {
            reason: unavailable("storage"),
        })
    }

    fn create_temp_dir(&self, _prefix: &str) -> Result<PathBuf, StorageError> {
        Err(StorageError::Denied {
            reason: unavailable("storage"),
        })
    }
}

impl HttpService for Unavailable {
    fn get(&self, _request: HttpRequest, _cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        Err(HttpError::Denied {
            reason: unavailable("HTTP"),
        })
    }

    fn send(
        &self,
        _request: HttpRequest,
        _cancel: &CancelToken,
    ) -> Result<HttpResponse, HttpError> {
        Err(HttpError::Denied {
            reason: unavailable("HTTP"),
        })
    }

    fn download_file(
        &self,
        _request: DownloadRequest,
        _progress: &dyn ProgressSink,
        _cancel: &CancelToken,
    ) -> Result<DownloadOutcome, HttpError> {
        Err(HttpError::Denied {
            reason: unavailable("HTTP"),
        })
    }
}

impl SettingsStore for Unavailable {
    fn load(&self, _scope: SettingsScope) -> Result<SettingsMap, StorageError> {
        Err(StorageError::Denied {
            reason: unavailable("settings"),
        })
    }

    fn save(&self, _scope: SettingsScope, _values: &SettingsMap) -> Result<(), StorageError> {
        Err(StorageError::Denied {
            reason: unavailable("settings"),
        })
    }
}

impl EnvironmentService for Unavailable {
    fn project_plain_vars(
        &self,
        _token: &SessionEnvToken,
    ) -> Result<BTreeMap<String, String>, ModuleError> {
        Err(ModuleError::denied(unavailable("environment")))
    }

    fn agent_env(&self, _token: &SessionEnvToken) -> Result<SecretEnv, ModuleError> {
        Err(ModuleError::denied(unavailable("environment")))
    }
}

impl SecretsService for Unavailable {
    fn get(&self, _name: &str) -> Result<Option<SecretString>, ModuleError> {
        Err(ModuleError::denied(unavailable("secrets")))
    }

    fn set(&self, _name: &str, _label: &str, _value: &SecretString) -> Result<(), ModuleError> {
        Err(ModuleError::denied(unavailable("secrets")))
    }

    fn delete(&self, _name: &str) -> Result<(), ModuleError> {
        Err(ModuleError::denied(unavailable("secrets")))
    }

    fn get_picked(&self, _reference: &str) -> Result<Option<SecretString>, ModuleError> {
        Err(ModuleError::denied(unavailable("secrets")))
    }
}

impl LogService for Unavailable {
    fn log(&self, _level: LogLevel, _target: &str, _message: &str) {}
}

impl NotificationService for Unavailable {
    fn notify(&self, _notification: Notification) -> Result<(), ModuleError> {
        Err(ModuleError::denied(unavailable("notification")))
    }

    fn clear(&self, _dedupe_key: &str) -> Result<(), ModuleError> {
        Err(ModuleError::denied(unavailable("notification")))
    }
}
