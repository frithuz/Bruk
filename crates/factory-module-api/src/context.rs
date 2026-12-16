//! What the host hands a module: its identity, facts about the host, and the host services.

use std::{fmt, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::{
    API_VERSION, ApiVersion, ModuleId,
    services::{
        EnvironmentService, HttpService, LogService, NotificationService, ProcessService,
        SecretsService, SettingsStore, StorageService, UiRefreshService, Unavailable,
        WorkspaceReadService,
    },
};

/// What accounts a provider may use in this host. Since API 0.6.
/// Missing authorization is deliberately isolated, including in a test host.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProviderLogins {
    /// No live providers. Tests inject a fake adapter and its own login fixtures.
    #[default]
    Isolated,
    /// Interactive disposable session. Only independent sign-ins in this profile.
    Private,
    /// Interactive persistent profile. Providers may use supported external logins.
    Shared,
}

impl ProviderLogins {
    pub fn allows_live(self) -> bool {
        matches!(self, Self::Private | Self::Shared)
    }

    pub fn allows_shared(self) -> bool {
        matches!(self, Self::Shared)
    }
}

/// Facts about the host a module runs in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HostInfo {
    /// Bruk's version (`"1.4.2"`).
    pub app_version: String,
    /// The module API version the host offers.
    pub api_version: ApiVersion,
    /// The operating system, as in `std::env::consts::OS` (`"macos"`).
    pub os: String,
    /// The CPU architecture, as in `std::env::consts::ARCH` (`"aarch64"`).
    pub arch: String,
    /// Which sign-ins this host permits (since API 0.6).
    #[serde(default)]
    pub provider_logins: ProviderLogins,
}

impl HostInfo {
    /// Describes this process: the current OS and architecture, and [`API_VERSION`].
    pub fn new(app_version: impl Into<String>) -> Self {
        Self {
            app_version: app_version.into(),
            api_version: API_VERSION,
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            provider_logins: ProviderLogins::default(),
        }
    }
}

setters!(HostInfo {
    with_api_version(api_version): exact ApiVersion;
    with_os(os): into String;
    with_arch(arch): into String;
    with_provider_logins(provider_logins): exact ProviderLogins;
});

#[cfg(test)]
#[test]
fn a_host_without_an_explicit_login_policy_is_isolated() {
    let host = HostInfo::new("1.0.0");
    assert!(!host.provider_logins.allows_live());
    let mut older = serde_json::to_value(host).unwrap();
    older.as_object_mut().unwrap().remove("provider_logins");
    let decoded: HostInfo = serde_json::from_value(older).unwrap();
    assert_eq!(decoded.provider_logins, ProviderLogins::Isolated);
    assert!(ProviderLogins::Private.allows_live());
    assert!(!ProviderLogins::Private.allows_shared());
}

/// The services the host offers a module, each already checking the module's capabilities.
///
/// A host builds this with [`HostServices::unavailable`] and the `with_*` setters; a service it
/// doesn't set refuses every call. Services added in later API versions start out unavailable the
/// same way, so hosts keep compiling.
#[derive(Clone)]
pub struct HostServices {
    process: Arc<dyn ProcessService>,
    storage: Arc<dyn StorageService>,
    http: Arc<dyn HttpService>,
    settings: Arc<dyn SettingsStore>,
    environment: Arc<dyn EnvironmentService>,
    log: Arc<dyn LogService>,
    notifications: Arc<dyn NotificationService>,
    secrets: Arc<dyn SecretsService>,
    workspace: Arc<dyn WorkspaceReadService>,
    ui_refresh: Arc<dyn UiRefreshService>,
}

impl HostServices {
    /// Services that refuse every call (and drop every log line).
    pub fn unavailable() -> Self {
        let unavailable = Arc::new(Unavailable);
        Self {
            process: unavailable.clone(),
            storage: unavailable.clone(),
            http: unavailable.clone(),
            settings: unavailable.clone(),
            environment: unavailable.clone(),
            log: unavailable.clone(),
            notifications: unavailable.clone(),
            secrets: unavailable.clone(),
            workspace: unavailable.clone(),
            ui_refresh: unavailable,
        }
    }

    #[must_use]
    pub fn with_process(mut self, service: Arc<dyn ProcessService>) -> Self {
        self.process = service;
        self
    }

    #[must_use]
    pub fn with_storage(mut self, service: Arc<dyn StorageService>) -> Self {
        self.storage = service;
        self
    }

    #[must_use]
    pub fn with_http(mut self, service: Arc<dyn HttpService>) -> Self {
        self.http = service;
        self
    }

    #[must_use]
    pub fn with_settings(mut self, service: Arc<dyn SettingsStore>) -> Self {
        self.settings = service;
        self
    }

    #[must_use]
    pub fn with_environment(mut self, service: Arc<dyn EnvironmentService>) -> Self {
        self.environment = service;
        self
    }

    #[must_use]
    pub fn with_log(mut self, service: Arc<dyn LogService>) -> Self {
        self.log = service;
        self
    }

    #[must_use]
    pub fn with_notifications(mut self, service: Arc<dyn NotificationService>) -> Self {
        self.notifications = service;
        self
    }

    #[must_use]
    pub fn with_secrets(mut self, service: Arc<dyn SecretsService>) -> Self {
        self.secrets = service;
        self
    }

    #[must_use]
    pub fn with_workspace(mut self, service: Arc<dyn WorkspaceReadService>) -> Self {
        self.workspace = service;
        self
    }

    #[must_use]
    pub fn with_ui_refresh(mut self, service: Arc<dyn UiRefreshService>) -> Self {
        self.ui_refresh = service;
        self
    }

    pub fn process(&self) -> &dyn ProcessService {
        self.process.as_ref()
    }

    pub fn storage(&self) -> &dyn StorageService {
        self.storage.as_ref()
    }

    pub fn http(&self) -> &dyn HttpService {
        self.http.as_ref()
    }

    pub fn settings(&self) -> &dyn SettingsStore {
        self.settings.as_ref()
    }

    pub fn environment(&self) -> &dyn EnvironmentService {
        self.environment.as_ref()
    }

    pub fn log(&self) -> &dyn LogService {
        self.log.as_ref()
    }

    pub fn notifications(&self) -> &dyn NotificationService {
        self.notifications.as_ref()
    }

    pub fn secrets(&self) -> &dyn SecretsService {
        self.secrets.as_ref()
    }

    /// What Bruk's window shows (since API 0.3).
    pub fn workspace(&self) -> &dyn WorkspaceReadService {
        self.workspace.as_ref()
    }

    /// Drawing the module's views again (since API 0.3).
    pub fn ui_refresh(&self) -> &dyn UiRefreshService {
        self.ui_refresh.as_ref()
    }
}

impl Default for HostServices {
    fn default() -> Self {
        Self::unavailable()
    }
}

impl fmt::Debug for HostServices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostServices").finish_non_exhaustive()
    }
}

/// Passed to every call into a module: which module it is, what host it runs in, and the host
/// services it may use. Cheap to clone; modules keep a clone for later.
#[derive(Debug, Clone)]
pub struct ModuleContext {
    module_id: ModuleId,
    host: HostInfo,
    services: HostServices,
    account: Option<crate::agent::AccountRef>,
    automatic: bool,
}

impl ModuleContext {
    pub fn new(module_id: ModuleId, host: HostInfo, services: HostServices) -> Self {
        Self {
            module_id,
            host,
            services,
            account: None,
            automatic: false,
        }
    }

    /// The host binds this once per operation or session. Neither a
    /// workflow input nor module settings can change the selection.
    #[must_use]
    pub fn with_account(mut self, account: crate::agent::AccountRef, automatic: bool) -> Self {
        self.account = Some(account);
        self.automatic = automatic;
        self
    }

    pub fn account(&self) -> Option<&crate::agent::AccountRef> {
        self.account.as_ref()
    }
    pub fn automatic(&self) -> bool {
        self.automatic
    }

    /// The private home for credentials, conversations and model caches.
    /// Installers continue to use the module's shared storage directory.
    pub fn account_data_dir(&self) -> Result<std::path::PathBuf, crate::services::StorageError> {
        use std::{fs, io::ErrorKind};
        let mut path = self.storage().data_dir()?;
        if let Some(account) = self.account().filter(|a| !a.is_legacy()) {
            for part in ["accounts", &account.id().replace(':', "-")] {
                path.push(part);
                if let Err(err) = fs::create_dir(&path)
                    && err.kind() != ErrorKind::AlreadyExists
                {
                    return Err(err.into());
                }
                if !fs::symlink_metadata(&path)?.is_dir() {
                    return Err(crate::services::StorageError::InvalidPath {
                        path: path.display().to_string(),
                        reason: "Account storage must stay inside this profile.".into(),
                    });
                }
            }
        }
        Ok(path)
    }

    pub fn module_id(&self) -> &ModuleId {
        &self.module_id
    }

    pub fn host(&self) -> &HostInfo {
        &self.host
    }

    pub fn services(&self) -> &HostServices {
        &self.services
    }

    pub fn process(&self) -> &dyn ProcessService {
        self.services.process()
    }

    pub fn storage(&self) -> &dyn StorageService {
        self.services.storage()
    }

    pub fn http(&self) -> &dyn HttpService {
        self.services.http()
    }

    pub fn settings(&self) -> &dyn SettingsStore {
        self.services.settings()
    }

    pub fn environment(&self) -> &dyn EnvironmentService {
        self.services.environment()
    }

    pub fn log(&self) -> &dyn LogService {
        self.services.log()
    }

    pub fn notifications(&self) -> &dyn NotificationService {
        self.services.notifications()
    }

    pub fn secrets(&self) -> &dyn SecretsService {
        self.services.secrets()
    }

    pub fn workspace(&self) -> &dyn WorkspaceReadService {
        self.services.workspace()
    }

    pub fn ui_refresh(&self) -> &dyn UiRefreshService {
        self.services.ui_refresh()
    }
}
