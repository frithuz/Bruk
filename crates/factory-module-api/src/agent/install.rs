//! Installing and updating an agent, and reporting its state.

use serde::{Deserialize, Serialize};

use super::AuthStatus;
use crate::{
    ProgressReport,
    settings::{Notice, SelectChoice},
};

/// What the user is told before an agent is downloaded for the first time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DownloadPreview {
    /// What gets downloaded (`"@openai/codex-acp"`).
    pub package_name: String,
    pub version: String,
    /// Where it comes from.
    pub source_url: String,
    #[serde(default)]
    pub estimated_size_bytes: Option<u64>,
    #[serde(default)]
    pub license_name: Option<String>,
    #[serde(default)]
    pub license_url: Option<String>,
}

impl DownloadPreview {
    pub fn new(
        package_name: impl Into<String>,
        version: impl Into<String>,
        source_url: impl Into<String>,
    ) -> Self {
        Self {
            package_name: package_name.into(),
            version: version.into(),
            source_url: source_url.into(),
            estimated_size_bytes: None,
            license_name: None,
            license_url: None,
        }
    }
}

setters!(DownloadPreview {
    with_estimated_size_bytes(estimated_size_bytes): some_exact u64;
    with_license_name(license_name): some String;
    with_license_url(license_url): some String;
});

/// Whether an agent is installed, and which version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum InstallStatus {
    NotInstalled {
        /// Set when the module can install the agent, for the consent prompt.
        #[serde(default)]
        download_preview: Option<DownloadPreview>,
    },
    Installing {
        #[serde(default)]
        target_version: Option<String>,
        #[serde(default)]
        progress: Option<ProgressReport>,
    },
    Installed {
        version: String,
        /// A newer version that can be installed.
        #[serde(default)]
        available_update: Option<String>,
        /// The version the agent is pinned to, if it is.
        #[serde(default)]
        pinned_version: Option<String>,
        /// The version [`AgentProvider::rollback_version`](super::AgentProvider::rollback_version)
        /// would go back to.
        #[serde(default)]
        rollback_version: Option<String>,
        /// Anything else worth showing (`"via the ACP Registry"`, a path).
        #[serde(default)]
        detail: Option<String>,
    },
    Error {
        message: String,
        /// Installing again might work (a network error, say).
        #[serde(default)]
        retryable: bool,
        /// A version that is still installed and usable, if any.
        #[serde(default)]
        installed_version: Option<String>,
    },
}

impl InstallStatus {
    /// [`InstallStatus::Installed`] with nothing but the version.
    pub fn installed(version: impl Into<String>) -> Self {
        Self::Installed {
            version: version.into(),
            available_update: None,
            pinned_version: None,
            rollback_version: None,
            detail: None,
        }
    }

    /// The version that can be used right now, if any.
    pub fn usable_version(&self) -> Option<&str> {
        match self {
            Self::Installed { version, .. } => Some(version),
            Self::Error {
                installed_version, ..
            } => installed_version.as_deref(),
            Self::NotInstalled { .. } | Self::Installing { .. } => None,
        }
    }
}

/// What [`AgentProvider::install_or_update`](super::AgentProvider::install_or_update) should do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case")]
#[non_exhaustive]
pub enum InstallRequest {
    /// Install the latest version, or update to it (unless pinned).
    InstallOrUpdate,
    /// Install exactly this version. With
    /// [`AgentCapabilities::supports_version_choice`](super::AgentCapabilities::supports_version_choice),
    /// it can be any version published, and the agent is pinned to it.
    InstallVersion { version: String },
    /// Only find out whether an update is available, and report it in
    /// [`InstallStatus::Installed::available_update`].
    CheckForUpdate,
}

/// An agent's state, shown in Settings and checked before a step or chat starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AgentStatus {
    pub install: InstallStatus,
    pub auth: AuthStatus,
    /// Models for pickers, as the agent's sessions offer them; empty when the agent doesn't say.
    #[serde(default)]
    pub available_models: Vec<SelectChoice>,
    /// Reasoning effort levels for pickers, written as the agent's sessions write them; empty when
    /// the agent doesn't say, and Bruk then takes the choices of the settings page's effort field.
    #[serde(default)]
    pub available_efforts: Vec<SelectChoice>,
    #[serde(default)]
    pub warnings: Vec<Notice>,
    /// Set when `auth` says signed in but the module couldn't ask the agent's provider whether
    /// the login works (Claude through Amazon Bedrock or Google Vertex AI reports signed in once
    /// the cloud is set up, without asking AWS or Google): what to do when the provider refuses it
    /// anyway, for people (`"…refresh your AWS credentials (aws sso login, say), or check that
    /// the model is enabled in the region"`). Such a status doesn't clear a sign-out a session
    /// found: the host keeps it, with this as why, until people try the step or chat again
    /// (Retry Step, Try Again) or sign in again. Since API 0.3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_unverified: Option<String>,
}

impl AgentStatus {
    pub fn new(install: InstallStatus, auth: AuthStatus) -> Self {
        Self {
            install,
            auth,
            available_models: Vec::new(),
            available_efforts: Vec::new(),
            warnings: Vec::new(),
            sign_in_unverified: None,
        }
    }

    /// Installed and signed in.
    pub fn is_ready(&self) -> bool {
        self.install.usable_version().is_some() && self.auth.is_signed_in()
    }
}

setters!(AgentStatus {
    with_model(available_models): push SelectChoice;
    with_models(available_models): extend SelectChoice;
    with_effort(available_efforts): push SelectChoice;
    with_efforts(available_efforts): extend SelectChoice;
    with_warning(warnings): push Notice;
    with_sign_in_unverified(sign_in_unverified): some String;
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_may_say_its_sign_in_is_unverified() {
        let status = AgentStatus::new(InstallStatus::installed("1.0.0"), AuthStatus::signed_in())
            .with_sign_in_unverified("Refresh your AWS credentials.");
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(value["sign_in_unverified"], "Refresh your AWS credentials.");
        assert_eq!(
            serde_json::from_value::<AgentStatus>(value).unwrap(),
            status
        );
        // A status from a module built before API 0.3 says nothing of it.
        let mut older = serde_json::to_value(AgentStatus::new(
            InstallStatus::installed("1.0.0"),
            AuthStatus::signed_in(),
        ))
        .unwrap();
        assert!(older.get("sign_in_unverified").is_none());
        older.as_object_mut().unwrap().remove("warnings");
        assert_eq!(
            serde_json::from_value::<AgentStatus>(older)
                .unwrap()
                .sign_in_unverified,
            None
        );
    }
}
