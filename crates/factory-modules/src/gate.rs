//! Capability checks in front of every host service: a module only gets what its manifest asks
//! for, built-in modules included.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use factory_module_api::{
    CancelToken, CapabilityRequest, ModuleError, ModuleManifest, ProgressSink, ViewId,
    secret::{SecretEnv, SecretString},
    services::{
        DiffSnapshot, DownloadOutcome, DownloadRequest, EnvironmentService, HttpError, HttpRequest,
        HttpResponse, HttpService, LogLevel, LogService, Notification, NotificationService,
        PipedProcess, ProcessError, ProcessExit, ProcessOutput, ProcessService, ProcessSpec,
        ProjectSnapshot, RunSnapshot, SecretsService, SessionEnvToken, SettingsScope,
        SettingsStore, StepOutput, StepSnapshot, StorageError, StorageService, UiRefreshService,
        WorkspaceReadService,
    },
    settings::SettingsMap,
};

use crate::{SettingsBackend, http::https_host};

pub(crate) struct ExternalAccess {
    pub(crate) settings: Arc<dyn SettingsBackend>,
    pub(crate) disconnected: CancelToken,
    pub(crate) quit: CancelToken,
}

pub(crate) struct Gate {
    manifest: ModuleManifest,
    // Only the host constructs this. Never infer trust from a module ID.
    external: Option<ExternalAccess>,
}

impl Gate {
    pub(crate) fn new(manifest: &ModuleManifest, external: Option<ExternalAccess>) -> Arc<Self> {
        Arc::new(Self {
            manifest: manifest.clone(),
            external,
        })
    }

    pub(crate) fn exporter(&self) -> bool {
        self.manifest.contributions.exporter.is_some()
            || self.manifest.contributions.artifact_exporter.is_some()
    }
    pub(crate) fn http_host(&self, url: &str) -> Result<String, HttpError> {
        if self.exporter() {
            crate::telemetry::endpoint_host(url)
                .map(str::to_owned)
                .ok_or_else(|| HttpError::Denied {
                    reason: "Invalid exporter address.".into(),
                })
        } else {
            https_host(url)
        }
    }

    pub(crate) fn external(&self) -> bool {
        self.external.is_some()
    }

    pub(crate) fn disconnected(&self) -> Option<&CancelToken> {
        self.external.as_ref().map(|access| &access.disconnected)
    }

    // The manifest describes this connection, even if a replacement is on
    // disk. Check the profile on every call and retire the old context at
    // disconnect. A later approval must never revive a retired connection.
    pub(crate) fn active(&self) -> Result<(), String> {
        if let Some(access) = &self.external
            && (access.disconnected.is_cancelled()
                || access.quit.is_cancelled()
                || !access
                    .settings
                    .external_state(&self.manifest.id)
                    .is_ok_and(|state| state.is_some_and(|state| state.allows(&self.manifest))))
        {
            return Err("This module is inactive or needs approval in Settings › Modules.".into());
        }
        Ok(())
    }

    fn check(&self, request: CapabilityRequest<'_>) -> Result<(), String> {
        self.authorize(request).inspect_err(|_| {
            log::warn!(target: "bruk::modules", "module={} denied={}", self.manifest.id, request.describe());
        })
    }

    // HTTP logs a single outcome for all hops, including denied redirects.
    pub(crate) fn authorize(&self, request: CapabilityRequest<'_>) -> Result<(), String> {
        self.active()?;
        if self.manifest.grants(request) {
            return Ok(());
        }
        Err(format!(
            "module `{}` can't do this without {}",
            self.manifest.id,
            request.describe()
        ))
    }
}

pub(crate) struct Gated<T> {
    inner: Arc<T>,
    gate: Arc<Gate>,
    pick_scope: Option<std::sync::Weak<()>>,
}

impl<T> Gated<T> {
    pub(crate) fn new(inner: Arc<T>, gate: Arc<Gate>) -> Self {
        Self {
            inner,
            gate,
            pick_scope: None,
        }
    }

    pub(crate) fn while_picking_for(mut self, lease: &Arc<()>) -> Self {
        self.pick_scope = Some(Arc::downgrade(lease));
        self
    }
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

    fn spawn_piped_with_exit(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
        report: Box<dyn FnOnce(u32, Option<ProcessExit>) + Send>,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        self.gate
            .check(CapabilityRequest::Process)
            .map_err(|reason| ProcessError::Denied { reason })?;
        self.inner.spawn_piped_with_exit(spec, cancel, report)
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
        let host = self.gate.http_host(&request.url)?;
        self.gate
            .check(CapabilityRequest::Network { host: &host })
            .map_err(|reason| HttpError::Denied { reason })?;
        self.inner.get(request, cancel)
    }

    fn send(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        let host = self.gate.http_host(&request.url)?;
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
        let host = https_host(&request.url)?;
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
    /// Plain variables aren't secrets: every module that holds a session's token may read them.
    fn project_plain_vars(
        &self,
        token: &SessionEnvToken,
    ) -> Result<BTreeMap<String, String>, ModuleError> {
        self.gate.active().map_err(ModuleError::denied)?;
        self.inner.project_plain_vars(token)
    }

    fn agent_env(&self, token: &SessionEnvToken) -> Result<SecretEnv, ModuleError> {
        self.gate
            .check(CapabilityRequest::AgentEnvironment)
            .map_err(ModuleError::denied)?;
        self.inner.agent_env(token)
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
        // A provider may keep its own sign-in under the Secrets grant.
        // A pick could route straight back into this provider, including
        // through a context it retained before the current invocation.
        if self.gate.manifest.contributions.secret_provider.is_some() {
            return Err(ModuleError::denied(
                "A secret provider cannot read picker selections.",
            ));
        }
        let check = || {
            self.gate
                .check(CapabilityRequest::Secrets)
                .map_err(ModuleError::denied)?;
            if self
                .pick_scope
                .as_ref()
                .is_some_and(|lease| lease.upgrade().is_none())
            {
                return Err(ModuleError::denied("This project operation has ended."));
            }
            Ok(())
        };
        check()?;
        let resolved = self.inner.get_picked(reference)?;
        // The user may have closed the session during a Keychain prompt.
        check()?;
        Ok(resolved)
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

impl<T: UiRefreshService> UiRefreshService for Gated<T> {
    fn refresh_view(&self, view: &ViewId) -> Result<(), ModuleError> {
        self.gate.active().map_err(ModuleError::denied)?;
        self.inner.refresh_view(view)
    }
}

impl<T: LogService> LogService for Gated<T> {
    fn log(&self, level: LogLevel, target: &str, message: &str) {
        // A provider may log a query or a short value before Bruk has
        // seen it. Never forward provider-controlled diagnostic strings.
        if self.gate.active().is_ok() && self.gate.manifest.contributions.secret_provider.is_none()
        {
            self.inner.log(level, target, message);
        }
    }

    fn agent_startup(&self) -> Box<dyn Send> {
        if self.gate.active().is_ok() {
            self.inner.agent_startup()
        } else {
            Box::new(())
        }
    }
}
