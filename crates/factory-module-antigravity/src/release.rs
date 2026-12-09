//! Google's Apple silicon CLI release feed, also used by the official agy installer.

use factory_acp::registry::{Registry, RegistryError};
use serde_json::{Value, json};

pub(crate) const HOST: &str = "antigravity-cli-auto-updater-974169037036.us-central1.run.app";
pub(crate) const URL: &str = "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/darwin_arm64.json";
pub(crate) const ID: &str = "antigravity-cli";

pub(crate) fn parse(manifest: Value) -> Result<Registry, RegistryError> {
    let field = |name: &str| {
        manifest[name]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| RegistryError::Invalid {
                message: format!("Google's Antigravity CLI manifest is missing {name}"),
            })
    };
    let archive = field("url")?;
    let hash = field("sha512")?;
    if !archive.starts_with("https://storage.googleapis.com/antigravity-public/antigravity-cli/")
        || !archive.ends_with(".tar.gz")
        || hash.len() != 128
        || !hash.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err(RegistryError::Invalid {
            message: "Invalid Antigravity CLI archive or SHA-512 digest".into(),
        });
    }
    Registry::from_value(json!({ "agents": [{
        "id": ID, "name": "Antigravity CLI", "version": field("version")?,
        "license": "proprietary", "license_url": "https://antigravity.google/terms",
        "distribution": { "binary": { "darwin-aarch64": {
            "archive": archive, "cmd": "./antigravity", "sha512": hash,
        } } }
    }] }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_acp::registry::Platform;

    #[test]
    fn reads_the_google_manifest_and_requires_the_published_hash() {
        let mut manifest = json!({
            "version": "1.5.27",
            "url": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.27-build/darwin-arm/cli_mac_arm64.tar.gz",
            "sha512": "ab".repeat(64)
        });
        let registry = parse(manifest.clone()).unwrap();
        let agent = registry.agent(ID).unwrap();
        let mac = agent.binary_for(&Platform::new("darwin-aarch64")).unwrap();
        assert_eq!(mac.cmd, "./antigravity");
        assert_eq!(mac.sha512.as_deref(), manifest["sha512"].as_str());
        manifest["sha512"] = json!("");
        assert!(parse(manifest).is_err());
    }
}
