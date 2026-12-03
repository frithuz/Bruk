//! Bruk owns this config. Keep the canonical directories from all sessions in one file.
//! Lock a separate inode so replacing the config never invalidates another writer's lock.

use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use factory_acp::{
    client::merge_json,
    sandbox::codex::{self as sandbox, INITIAL_MODE_ENV},
    sign_in::codex as login,
};
use factory_module_api::{
    CancelToken, ModuleContext, ModuleError,
    agent::SessionStartRequest,
    services::{ProcessEnvMode, ProcessSpec, StorageError},
};
use serde_json::{Value, json};

pub(crate) struct LockedHome {
    pub path: PathBuf,
    _lock: File,
}

pub(crate) fn storage_error(err: io::Error) -> ModuleError {
    StorageError::from(err).into()
}

impl LockedHome {
    pub fn open(ctx: &ModuleContext, cancel: &CancelToken) -> Result<Self, ModuleError> {
        let dir = ctx
            .storage()
            .data_dir()?
            .canonicalize()
            .map_err(storage_error)?
            .join("codex-home");
        fs::create_dir_all(&dir).map_err(storage_error)?;
        let path = dir.canonicalize().map_err(storage_error)?;
        if path != dir || path.to_str().is_none() {
            return Err(ModuleError::other(
                "The private Codex home must be a UTF-8 directory inside the module’s data folder",
            ));
        }
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.join(".bruk.lock"))
            .map_err(storage_error)?;
        loop {
            if cancel.is_cancelled() {
                return Err(ModuleError::Cancelled);
            }
            match file.try_lock() {
                Ok(()) => return Ok(Self { path, _lock: file }),
                Err(fs::TryLockError::WouldBlock) => {
                    cancel.wait_timeout(Duration::from_millis(25));
                }
                Err(fs::TryLockError::Error(err)) => return Err(storage_error(err)),
            }
        }
    }

    pub fn current_login(
        &self,
        user_file: Option<&Path>,
    ) -> Result<login::PrivateLogin, ModuleError> {
        match user_file {
            Some(file) => login::link_user_login(&self.path, file),
            None => login::PrivateLogin::read(&self.path),
        }
        .map_err(storage_error)
    }

    pub fn write_config(
        &self,
        request: Option<&SessionStartRequest>,
        os: &str,
    ) -> Result<(), ModuleError> {
        let path = self.path.join("config.toml");
        let existing = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
            Err(err) => return Err(storage_error(err)),
        };
        let mut previous: toml::Table = toml::from_str(&existing).map_err(|err| {
            ModuleError::other(format!("Invalid private Codex config: {}", err.message()))
        })?;
        // Only carry forward project names. In particular, never inherit MCP servers,
        // features or trust levels from a config an older version may have left behind.
        let mut projects = toml::Table::new();
        if let Some(toml::Value::Table(prior)) = previous.remove("projects") {
            for (name, _) in prior {
                projects.insert(
                    name,
                    toml::Value::Table(toml::toml! { trust_level = "untrusted" }),
                );
            }
        }
        if let Some(request) = request {
            for dir in std::iter::once(&request.working_dir)
                .chain(&request.project_root)
                .chain(&request.additional_dirs)
            {
                let real = dir.canonicalize().map_err(storage_error)?;
                let name = real
                    .to_str()
                    .ok_or_else(|| ModuleError::other("Codex needs a UTF-8 workspace path"))?;
                projects.insert(
                    name.to_owned(),
                    toml::Value::Table(toml::toml! { trust_level = "untrusted" }),
                );
            }
        }
        let mut config = toml::toml! {
            [features]
            apps = false
            plugins = false
            remote_plugin = false
            plugin_sharing = false
            hooks = false
        };
        // Existing file credentials (including links) must stay readable. A new private
        // login on macOS lives in the Keychain item scoped to the canonical CODEX_HOME.
        let keyring = os == "macos"
            && login::PrivateLogin::read(&self.path).map_err(storage_error)?
                == login::PrivateLogin::None;
        config.insert(
            "cli_auth_credentials_store".into(),
            toml::Value::String(if keyring { "keyring" } else { "file" }.into()),
        );
        config.insert("projects".into(), toml::Value::Table(projects));
        let text = toml::to_string(&config).map_err(|err| ModuleError::other(err.to_string()))?;
        if text != existing {
            let mut staged = tempfile::NamedTempFile::new_in(&self.path).map_err(storage_error)?;
            staged.write_all(text.as_bytes()).map_err(storage_error)?;
            staged
                .persist(path)
                .map_err(|err| storage_error(err.error))?;
        }
        Ok(())
    }

    pub fn process(
        &self,
        spec: ProcessSpec,
        request: Option<&SessionStartRequest>,
    ) -> Result<ProcessSpec, ModuleError> {
        let mut exclude: Vec<String> =
            match request.and_then(|r| r.config_overrides.get(crate::settings::EXCLUDE)) {
                Some(value) => serde_json::from_value(value.clone()).map_err(|_| {
                    ModuleError::other(
                        "Shell environment exclusions must be a list of variable names or patterns",
                    )
                })?,
                None => Vec::new(),
            };
        if !exclude.iter().any(|name| name == "CODEX_CONFIG") {
            exclude.push("CODEX_CONFIG".into());
        }
        let mut config = json!({
            "developer_instructions": "",
            "skills": {"include_instructions": false, "bundled": {"enabled": false}},
            "shell_environment_policy": {"exclude": exclude}
        });
        // A session's own part: Codex's own subagents off, and Bruk's own MCP server, with its
        // token, which goes here rather than in ACP: only here can it be told not to ask, to run
        // calls side by side and to wait long enough. The commands Codex runs never see this
        // variable (`exclude` above).
        if let Some(request) = request {
            merge_json(&mut config, Value::Object(sandbox::session_config(request)));
        }
        Ok(spec
            .with_current_dir(&self.path)
            .with_env_mode(request.map_or(ProcessEnvMode::Minimal, |r| {
                ProcessEnvMode::Session(r.env_token.clone())
            }))
            .with_required_env("CODEX_HOME", self.path.display().to_string())
            .with_required_env("CODEX_CONFIG", config.to_string())
            .with_required_env(INITIAL_MODE_ENV.0, INITIAL_MODE_ENV.1)
            .with_required_env("DISABLE_MCP_CONFIG_FILTERING", "true")
            .with_env_remove("CODEX_PATH")
            .with_env_remove("APP_SERVER_LOGS"))
    }
}
