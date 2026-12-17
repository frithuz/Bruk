//! Wraps the fakes so they refuse what the module's capabilities don't cover, as the real host
//! does.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use crate::{
    CancelToken, Capability, CapabilityRequest, ModuleError, ModuleId, ProgressSink,
    secret::{SecretEnv, SecretString},
    services::{
        DiffSnapshot, DownloadOutcome, DownloadRequest, EnvironmentService, HttpError, HttpRequest,
        HttpResponse, HttpService, LogLevel, LogService, Notification, NotificationService,
        PipedProcess, ProcessError, ProcessOutput, ProcessService, ProcessSpec, ProjectSnapshot,
        RunSnapshot, SecretsService, SessionEnvToken, SettingsScope, SettingsStore, StepOutput,
        StepSnapshot, StorageError, StorageService, WorkspaceReadService,
    },
    settings::SettingsMap,
};

pub(super) struct Gate {
    module_id: ModuleId,
    /// `None` grants everything.
    grants: Option<Vec<Capability>>,
    secret_provider: bool,
}

impl Gate {
    pub(super) fn new(
        module_id: ModuleId,
        grants: Option<Vec<Capability>>,
        secret_provider: bool,
    ) -> Self {
        Self {
            module_id,
            grants,
            secret_provider,
        }
    }

    fn check(&self, request: CapabilityRequest<'_>) -> Result<(), String> {
        match &self.grants {
            Some(grants) if !Capability::granted(grants, request) => Err(format!(
                "module `{}` can't do this without {}",
                self.module_id,
                request.describe()
            )),
            _ => Ok(()),
        }
    }
}

pub(super) struct Gated<T> {
    inner: Arc<T>,
    gate: Arc<Gate>,
}

impl<T> Gated<T> {
    pub(super) fn new(inner: Arc<T>, gate: Arc<Gate>) -> Self {
        Self { inner, gate }
    }
}

/// The lowercase host of an `http(s)://` URL.
pub(super) fn url_host(url: &str) -> Result<String, HttpError> {
    let invalid = |reason: &str| HttpError::InvalidUrl {
        url: url.to_owned(),
        reason: reason.to_owned(),
    };
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| invalid("it has no scheme"))?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return Err(invalid("only http and https URLs can be fetched"));
    }
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let host_and_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host_and_port.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => host_and_port,
    };
    if host.is_empty() {
        return Err(invalid("it has no host"));
    }
    Ok(host.to_ascii_lowercase())
}

impl<T: ProcessService> ProcessService for Gated<T> {
    fn run(&self, spec: ProcessSpec, cancel: &CancelToken) -> Result<ProcessOutput, ProcessError> {
        self.gate
            .check(CapabilityRequest::Process)
            .map_err(|reason| ProcessError::Denied { reason })?;
        self.inner.run(spec, cancel)
    }

    fn spawn_piped(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        self.gate
            .check(CapabilityRequest::Process)
            .map_err(|reason| ProcessError::Denied { reason })?;
        self.inner.spawn_piped(spec, cancel)
    }

    fn login_shell_path(&self) -> Result<Vec<PathBuf>, ProcessError> {
        self.gate
            .check(CapabilityRequest::LoginShellPath)
            .map_err(|reason| ProcessError::Denied { reason })?;
        self.inner.login_shell_path()
    }
}

impl<T: StorageService> StorageService for Gated<T> {
    fn data_dir(&self) -> Result<PathBuf, StorageError> {
        self.gate
            .check(CapabilityRequest::Storage)
            .map_err(|reason| StorageError::Denied { reason })?;
        self.inner.data_dir()
    }

    fn cache_dir(&self) -> Result<PathBuf, StorageError> {
        self.gate
            .check(CapabilityRequest::Storage)
            .map_err(|reason| StorageError::Denied { reason })?;
        self.inner.cache_dir()
    }

    fn create_temp_dir(&self, prefix: &str) -> Result<PathBuf, StorageError> {
        self.gate
            .check(CapabilityRequest::Storage)
            .map_err(|reason| StorageError::Denied { reason })?;
        self.inner.create_temp_dir(prefix)
    }
}

impl<T: HttpService> HttpService for Gated<T> {
    fn get(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        let host = url_host(&request.url)?;
        self.gate
            .check(CapabilityRequest::Network { host: &host })
            .map_err(|reason| HttpError::Denied { reason })?;
        self.inner.get(request, cancel)
    }

    fn send(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        let host = url_host(&request.url)?;
        self.gate
            .check(CapabilityRequest::Network { host: &host })
            .map_err(|reason| HttpError::Denied { reason })?;
        self.inner.send(request, cancel)
    }

    fn download_file(
        &self,
        request: DownloadRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<DownloadOutcome, HttpError> {
        let host = url_host(&request.url)?;
        self.gate
            .check(CapabilityRequest::Network { host: &host })
            .and_then(|()| self.gate.check(CapabilityRequest::Storage))
            .map_err(|reason| HttpError::Denied { reason })?;
        self.inner.download_file(request, progress, cancel)
    }
}

impl<T: SettingsStore> SettingsStore for Gated<T> {
    fn load(&self, scope: SettingsScope) -> Result<SettingsMap, StorageError> {
        self.gate
            .check(CapabilityRequest::Settings)
            .map_err(|reason| StorageError::Denied { reason })?;
        self.inner.load(scope)
    }

    fn save(&self, scope: SettingsScope, values: &SettingsMap) -> Result<(), StorageError> {
        self.gate
            .check(CapabilityRequest::Settings)
            .map_err(|reason| StorageError::Denied { reason })?;
        self.inner.save(scope, values)
    }
}

impl<T: EnvironmentService> EnvironmentService for Gated<T> {
    fn project_plain_vars(
        &self,
        token: &SessionEnvToken,
    ) -> Result<BTreeMap<String, String>, ModuleError> {
        self.inner.project_plain_vars(token)
    }

    fn agent_env(&self, token: &SessionEnvToken) -> Result<SecretEnv, ModuleError> {
        self.gate
            .check(CapabilityRequest::AgentEnvironment)
            .map_err(ModuleError::denied)?;
        self.inner.agent_env(token)
    }
}

impl<T: LogService> LogService for Gated<T> {
    fn log(&self, level: LogLevel, target: &str, message: &str) {
        self.inner.log(level, target, message);
    }
}

impl<T: NotificationService> NotificationService for Gated<T> {
    fn notify(&self, notification: Notification) -> Result<(), ModuleError> {
        self.gate
            .check(CapabilityRequest::Notifications)
            .map_err(ModuleError::denied)?;
        self.inner.notify(notification)
    }

    fn clear(&self, dedupe_key: &str) -> Result<(), ModuleError> {
        self.gate
            .check(CapabilityRequest::Notifications)
            .map_err(ModuleError::denied)?;
        self.inner.clear(dedupe_key)
    }
}

impl<T: SecretsService> SecretsService for Gated<T> {
    fn get(&self, name: &str) -> Result<Option<SecretString>, ModuleError> {
        self.gate
            .check(CapabilityRequest::Secrets)
            .map_err(ModuleError::denied)?;
        self.inner.get(name)
    }

    fn set(&self, name: &str, label: &str, value: &SecretString) -> Result<(), ModuleError> {
        self.gate
            .check(CapabilityRequest::Secrets)
            .map_err(ModuleError::denied)?;
        self.inner.set(name, label, value)
    }

    fn delete(&self, name: &str) -> Result<(), ModuleError> {
        self.gate
            .check(CapabilityRequest::Secrets)
            .map_err(ModuleError::denied)?;
        self.inner.delete(name)
    }

    fn get_picked(&self, reference: &str) -> Result<Option<SecretString>, ModuleError> {
        self.gate
            .check(CapabilityRequest::Secrets)
            .map_err(ModuleError::denied)?;
        if self.gate.secret_provider {
            return Err(ModuleError::denied(
                "Secret providers cannot read picked secrets.",
            ));
        }
        self.inner.get_picked(reference)
    }
}

impl<T: WorkspaceReadService> WorkspaceReadService for Gated<T> {
    fn selected_project(&self) -> Result<Option<ProjectSnapshot>, ModuleError> {
        self.gate
            .check(CapabilityRequest::WorkspaceRead)
            .map_err(ModuleError::denied)?;
        self.inner.selected_project()
    }

    fn active_run(&self) -> Result<Option<RunSnapshot>, ModuleError> {
        self.gate
            .check(CapabilityRequest::WorkspaceRead)
            .map_err(ModuleError::denied)?;
        self.inner.active_run()
    }

    fn selected_step(&self) -> Result<Option<StepSnapshot>, ModuleError> {
        self.gate
            .check(CapabilityRequest::WorkspaceRead)
            .map_err(ModuleError::denied)?;
        self.inner.selected_step()
    }

    fn step_output(&self, step: usize) -> Result<Option<StepOutput>, ModuleError> {
        self.gate
            .check(CapabilityRequest::WorkspaceRead)
            .map_err(ModuleError::denied)?;
        self.inner.step_output(step)
    }

    fn run_diff(&self) -> Result<Option<DiffSnapshot>, ModuleError> {
        self.gate
            .check(CapabilityRequest::WorkspaceRead)
            .map_err(ModuleError::denied)?;
        self.inner.run_diff()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_host_strips_user_info_and_ports() {
        assert_eq!(
            url_host("https://NodeJS.org/dist/index.json").unwrap(),
            "nodejs.org"
        );
        assert_eq!(
            url_host("https://u:p@cdn.example.com:8443/x?y").unwrap(),
            "cdn.example.com"
        );
        assert_eq!(url_host("http://localhost:3000").unwrap(), "localhost");
        assert!(matches!(
            url_host("file:///etc/passwd"),
            Err(HttpError::InvalidUrl { .. })
        ));
        assert!(matches!(
            url_host("nodejs.org"),
            Err(HttpError::InvalidUrl { .. })
        ));
        assert!(matches!(
            url_host("https:///x"),
            Err(HttpError::InvalidUrl { .. })
        ));
    }
}
