//! The ACP Registry: the agents that speak the Agent Client Protocol, and where to get the latest
//! version of each.
//!
//! [`Registry`] is the document at [`REGISTRY_URL`]. [`RegistryClient`] fetches it through the
//! host's HTTP service, keeps the last copy in the module's cache folder for offline use, and
//! fetches it again once its copy is older than the refresh interval. [`RegistryRefresher`] does
//! that on a thread of its own: once when it starts, at launch, then periodically.
//!
//! The registry lists only each agent's latest version. Bruk reads it live rather than pinning
//! versions in its own releases, so a new version is on offer as soon as its authors publish it.
//! Nothing updates by itself: the user updates an agent, or keeps the version it has, from the
//! agent's page.

mod client;
mod refresher;

use std::{collections::BTreeMap, fmt};

use factory_module_api::{HostInfo, ModuleError};
use serde::{Deserialize, Deserializer, Serialize};

pub use client::{
    CACHE_FILE, DEFAULT_REFRESH_INTERVAL, DEFAULT_RETRY_INTERVAL, Freshness, RegistryClient,
    RegistrySnapshot,
};
pub use refresher::RegistryRefresher;

/// Where the live registry is.
pub const REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

/// The registry's host, for a module's [`Capability::network`] list. Downloads come from each
/// agent's own hosts and the hosts they redirect to, which the module lists as well.
///
/// [`Capability::network`]: factory_module_api::Capability::network
pub const REGISTRY_HOST: &str = "cdn.agentclientprotocol.com";

/// The major version of the registry format this crate reads (`"version": "1.0.0"`).
pub const FORMAT_MAJOR: u64 = 1;

/// Why the registry couldn't be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RegistryError {
    /// It couldn't be fetched, and there's no earlier copy.
    #[error("couldn't reach the ACP Registry: {message}")]
    Unavailable { message: String },
    /// It came back in a form this version of Bruk can't read.
    #[error("couldn't read the ACP Registry: {message}")]
    Invalid { message: String },
    #[error("cancelled")]
    Cancelled,
}

impl From<RegistryError> for ModuleError {
    fn from(err: RegistryError) -> Self {
        match err {
            RegistryError::Cancelled => ModuleError::Cancelled,
            other => ModuleError::other(other.to_string()),
        }
    }
}

/// The registry document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Registry {
    /// The document format's version (`"1.0.0"`), not any agent's.
    #[serde(default)]
    pub version: String,
    /// Entries that can't be read are left out, so one malformed entry doesn't hide the others.
    #[serde(default, deserialize_with = "lenient_agents")]
    pub agents: Vec<RegistryAgent>,
}

impl Registry {
    /// Reads a registry document, refusing one in a format this crate doesn't read.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, RegistryError> {
        let value: serde_json::Value = serde_json::from_slice(bytes).map_err(invalid)?;
        Self::from_value(value)
    }

    /// Like [`Registry::from_slice`], from JSON already parsed.
    pub fn from_value(value: serde_json::Value) -> Result<Self, RegistryError> {
        let registry: Self = serde_json::from_value(value).map_err(invalid)?;
        registry.check_format()?;
        Ok(registry)
    }

    /// The entry with this id (`"claude-acp"`).
    pub fn agent(&self, id: &str) -> Option<&RegistryAgent> {
        self.agents.iter().find(|agent| agent.id == id)
    }

    fn check_format(&self) -> Result<(), RegistryError> {
        // Documents without a version are read as the current format.
        if self.version.is_empty() {
            return Ok(());
        }
        let major = self.version.split('.').next().unwrap_or_default();
        if major.parse::<u64>() == Ok(FORMAT_MAJOR) {
            Ok(())
        } else {
            Err(RegistryError::Invalid {
                message: format!(
                    "it's in format {}, and this version of Bruk reads format {FORMAT_MAJOR}",
                    self.version
                ),
            })
        }
    }
}

fn invalid(err: serde_json::Error) -> RegistryError {
    RegistryError::Invalid {
        message: err.to_string(),
    }
}

fn lenient_agents<'de, D>(deserializer: D) -> Result<Vec<RegistryAgent>, D::Error>
where
    D: Deserializer<'de>,
{
    let entries = Vec::<serde_json::Value>::deserialize(deserializer)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect())
}

/// One agent in the registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RegistryAgent {
    /// `"claude-acp"`.
    pub id: String,
    /// `"Claude Agent"`.
    pub name: String,
    /// The latest version, the only one the registry lists.
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub website: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub authors: Vec<String>,
    /// An SPDX expression, or `"proprietary"`.
    #[serde(default)]
    pub license: Option<String>,
    /// The agent's license or terms, which Bruk links rather than ships.
    #[serde(default)]
    pub license_url: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub distribution: Distribution,
}

impl RegistryAgent {
    /// The binary download for `platform`, if the agent offers one.
    pub fn binary_for(&self, platform: &Platform) -> Option<&BinaryTarget> {
        self.distribution.binary.get(platform.as_str())
    }
}

/// How an agent is distributed. An agent can offer several.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Distribution {
    /// Archives per platform, by the registry's platform names (`"darwin-aarch64"`).
    #[serde(default)]
    pub binary: BTreeMap<String, BinaryTarget>,
    /// An npm package, which the registry expects to be run with `npx`.
    #[serde(default)]
    pub npx: Option<PackageTarget>,
    /// A Python package, which the registry expects to be run with `uvx`.
    #[serde(default)]
    pub uvx: Option<PackageTarget>,
}

/// An archive for one platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BinaryTarget {
    /// The archive's URL.
    pub archive: String,
    /// The program to run, relative to the unpacked archive (`"./claude-agent-acp"`).
    pub cmd: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The archive's SHA-256 in hex, as published by the ACP Registry.
    #[serde(default)]
    pub sha256: Option<String>,
    /// Hex digest from a vendor release manifest.
    #[serde(default)]
    pub sha512: Option<String>,
}

/// A package from a package registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PackageTarget {
    /// The package and its version (`"@agentclientprotocol/codex-acp@2.12.1"`).
    pub package: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl PackageTarget {
    /// For an npm package: the name and the version (`("@agentclientprotocol/codex-acp",
    /// Some("2.12.1"))`).
    pub fn npm_name_and_version(&self) -> (&str, Option<&str>) {
        let spec = self.package.as_str();
        // A scoped name starts with `@`, so the version's `@` comes after the first character.
        match spec.get(1..).and_then(|rest| rest.rfind('@')) {
            Some(at) => {
                let version = &spec[at + 2..];
                (&spec[..at + 1], (!version.is_empty()).then_some(version))
            }
            None => (spec, None),
        }
    }
}

/// A platform, by the registry's name for it (`"darwin-aarch64"`, `"linux-x86_64"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Platform(String);

impl Platform {
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// The registry's name for the platform `host` runs on, if the registry has one and Bruk
    /// installs from it there. Bruk runs on Apple silicon only, so the only Mac is
    /// `"darwin-aarch64"`.
    pub fn of_host(host: &HostInfo) -> Option<Self> {
        let name = match (host.os.as_str(), host.arch.as_str()) {
            ("macos", "aarch64") => "darwin-aarch64",
            ("linux", "aarch64") => "linux-aarch64",
            ("linux", "x86_64") => "linux-x86_64",
            ("windows", "aarch64") => "windows-aarch64",
            ("windows", "x86_64") => "windows-x86_64",
            _ => return None,
        };
        Some(Self(name.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The three entries Bruk uses, as the live registry lists them (trimmed).
    fn document() -> serde_json::Value {
        json!({
            "version": "1.0.0",
            "agents": [
                {
                    "id": "claude-acp",
                    "name": "Claude Agent",
                    "version": "0.113.0",
                    "description": "ACP wrapper for Anthropic's Claude",
                    "repository": "https://github.com/agentclientprotocol/claude-agent-acp",
                    "authors": ["Anthropic", "Zed Industries", "JetBrains"],
                    "license": "proprietary",
                    "license_url": "https://github.com/agentclientprotocol/claude-agent-acp/blob/main/LICENSE",
                    "distribution": {
                        "binary": {
                            "darwin-aarch64": {
                                "archive": "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v0.113.0/claude-agent-acp-darwin-arm64.zip",
                                "cmd": "./claude-agent-acp",
                                "sha256": "68064a101b35cb4b671861270909435c083fdcd35701043394d6e376b192b482"
                            },
                            "darwin-x86_64": {
                                "archive": "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v0.113.0/claude-agent-acp-darwin-x64.zip",
                                "cmd": "./claude-agent-acp",
                                "sha256": "3ecfe12daa3171bc9a2dbdb07b616ac053e360aa548f69c61f051b8450d9078b"
                            }
                        },
                        "npx": { "package": "@agentclientprotocol/claude-agent-acp@0.113.0" }
                    },
                    "icon": "https://cdn.agentclientprotocol.com/registry/v1/latest/claude-acp.svg"
                },
                {
                    "id": "antigravity-acp",
                    "name": "Google Antigravity",
                    "version": "1.5.2",
                    "license": "proprietary",
                    "license_url": "https://antigravity.google/terms",
                    "distribution": {
                        "binary": {
                            "darwin-aarch64": {
                                "archive": "https://dl.google.com/agy-extensions/releases/macos/agy-acp-server-1.5.2-darwin-arm64.zip",
                                "cmd": "./agy_acp_server.par",
                                "sha256": "123a16d5c40a8ac99e20f01a62b68dd860fd96b1c528dfb8eaa37ca8733d4845"
                            },
                            "linux-x86_64": {
                                "archive": "https://dl.google.com/agy-extensions/releases/linux/agy-acp-server-1.5.2-linux-x86_64.zip",
                                "cmd": "./agy_acp_server.par",
                                "args": ["--uid="],
                                "sha256": "99dd8612450805011619d7b8447ce374c289e00549d8557f36790e1dd6256852"
                            }
                        }
                    }
                },
                {
                    "id": "codex-acp",
                    "name": "Codex",
                    "version": "2.12.1",
                    "license": "Apache-2.0",
                    "distribution": {
                        "npx": { "package": "@agentclientprotocol/codex-acp@2.12.1" }
                    }
                }
            ],
            "extensions": []
        })
    }

    #[test]
    fn reads_the_entries_bruk_uses() {
        let registry = Registry::from_value(document()).unwrap();
        assert_eq!(registry.agents.len(), 3);

        let claude = registry.agent("claude-acp").unwrap();
        assert_eq!(claude.version, "0.113.0");
        assert_eq!(claude.license.as_deref(), Some("proprietary"));
        let mac = claude.binary_for(&Platform::new("darwin-aarch64")).unwrap();
        assert_eq!(mac.cmd, "./claude-agent-acp");
        assert!(mac.args.is_empty());
        assert!(mac.archive.ends_with("claude-agent-acp-darwin-arm64.zip"));
        assert!(claude.binary_for(&Platform::new("linux-x86_64")).is_none());

        let antigravity = registry.agent("antigravity-acp").unwrap();
        let linux = antigravity
            .binary_for(&Platform::new("linux-x86_64"))
            .unwrap();
        assert_eq!(linux.args, ["--uid="]);

        let codex = registry.agent("codex-acp").unwrap();
        assert!(codex.distribution.binary.is_empty());
        let npx = codex.distribution.npx.as_ref().unwrap();
        assert_eq!(
            npx.npm_name_and_version(),
            ("@agentclientprotocol/codex-acp", Some("2.12.1"))
        );
    }

    #[test]
    fn a_malformed_entry_does_not_hide_the_others() {
        let mut document = document();
        document["agents"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "id": "broken", "distribution": "nonsense" }));
        let registry = Registry::from_value(document).unwrap();
        assert_eq!(registry.agents.len(), 3);
        assert!(registry.agent("broken").is_none());
    }

    #[test]
    fn documents_in_another_format_are_refused() {
        let mut document = document();
        document["version"] = json!("2.0.0");
        let err = Registry::from_value(document).unwrap_err();
        assert!(matches!(err, RegistryError::Invalid { .. }), "{err}");
        assert!(err.to_string().contains("format 2.0.0"), "{err}");

        assert!(matches!(
            Registry::from_slice(b"<html>"),
            Err(RegistryError::Invalid { .. })
        ));
        let unversioned = Registry::from_slice(br#"{"agents": []}"#).unwrap();
        assert!(unversioned.agents.is_empty());
    }

    #[test]
    fn npm_specs_split_into_name_and_version() {
        let package = |spec: &str| PackageTarget {
            package: spec.to_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
        };
        assert_eq!(
            package("droid@1.23.0").npm_name_and_version(),
            ("droid", Some("1.23.0"))
        );
        assert_eq!(
            package("@scope/name").npm_name_and_version(),
            ("@scope/name", None)
        );
        assert_eq!(package("plain").npm_name_and_version(), ("plain", None));
        assert_eq!(package("plain@").npm_name_and_version(), ("plain", None));
    }

    #[test]
    fn platforms_use_the_registry_names() {
        let mac = |arch: &str| HostInfo::new("1.0.0").with_os("macos").with_arch(arch);
        assert_eq!(
            Platform::of_host(&mac("aarch64")).unwrap().as_str(),
            "darwin-aarch64"
        );
        // Bruk runs on Apple silicon only, so a Mac on another architecture gets nothing.
        assert!(Platform::of_host(&mac("x86_64")).is_none());
        assert!(Platform::of_host(&mac("powerpc")).is_none());
        let linux = HostInfo::new("1.0.0").with_os("linux").with_arch("x86_64");
        assert_eq!(
            Platform::of_host(&linux).unwrap().to_string(),
            "linux-x86_64"
        );
    }
}
