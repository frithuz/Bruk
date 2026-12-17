//! The common language of Bruk and native modules. See `protocol/1.0`.
//! Neither side needs the desktop or a particular async runtime.

mod callbacks;
mod frame;
pub mod provider;
mod registration;
mod transport;
mod verification;

pub use callbacks::{Callback, Callbacks};
use frame::Frame;
pub use frame::{MAX_CHUNK, MAX_FRAME, MAX_ID, MAX_PENDING, RpcError, drain_stderr};
pub use registration::Registration;
pub use transport::Peer;
pub use verification::{decode_evidence, validate_evidence};

use factory_module_api::{API_VERSION, ApiVersion, ApiVersionMismatch, HostInfo, ModuleManifest};
use serde::{Deserialize, Serialize};

/// Wire versions are independent of both the package and its module API.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

pub const PROTOCOL: ProtocolVersion = ProtocolVersion { major: 1, minor: 0 };
pub const VERIFY: &str = "operation.verify";

/// Host offer in `module.hello`. Peers ignore additive fields, but a feature
/// must be selected by both sides before it can change behaviour.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub protocol: ProtocolVersion,
    pub api_version: ApiVersion,
    pub features: Vec<String>,
}

impl Default for Offer {
    fn default() -> Self {
        Self {
            protocol: PROTOCOL,
            api_version: API_VERSION,
            features: vec![
                VERIFY.into(),
                provider::FEATURE.into(),
                factory_module_api::exporter::FEATURE.into(),
                factory_module_api::exporter::LOGS_FEATURE.into(),
                factory_module_api::artifact::FEATURE.into(),
            ],
        }
    }
}

/// The same declaration appears in module.json and in the hello response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: ProtocolVersion,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub required_features: Vec<String>,
    #[serde(deserialize_with = "checked_manifest")]
    pub manifest: ModuleManifest,
}

// An unknown field in a permission can silently widen access. In particular,
// a misspelling of "hosts" would otherwise default to unrestricted network.
// Keep the API's defaults and use its own serialization to identify each
// variant's fields, so there's only one list of capabilities to maintain.
fn checked_manifest<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<ModuleManifest, D::Error> {
    use serde::de::Error;
    let raw = serde_json::Value::deserialize(input)?;
    // Serde also accepts structs as positional arrays. They would bypass
    // field checks and change meaning when new contributions are added.
    if !raw.is_object() || raw.get("contributions").is_some_and(|c| !c.is_object()) {
        return Err(D::Error::custom("invalid module manifest"));
    }
    if let Some(themes) = raw
        .pointer("/contributions/themes")
        .and_then(|v| v.as_array())
        && themes.iter().any(|theme| {
            !theme.is_object() || !theme["light"].is_object() || !theme["dark"].is_object()
        })
    {
        return Err(D::Error::custom("invalid color theme declaration"));
    }
    if let Some(groups) = raw.pointer("/contributions/definitions")
        && !registration::definition_groups(groups)
    {
        return Err(D::Error::custom("invalid module definition groups"));
    }
    if raw
        .pointer("/contributions/exporter")
        .is_some_and(|value| !value.is_object())
    {
        return Err(D::Error::custom("invalid exporter declaration"));
    }
    if raw
        .pointer("/contributions/artifact_exporter")
        .is_some_and(|value| !value.is_object())
    {
        return Err(D::Error::custom("invalid artifact exporter declaration"));
    }
    if let Some(decl) = raw.pointer("/contributions/secret_provider") {
        provider::descriptor(decl).map_err(D::Error::custom)?;
    }
    let manifest = ModuleManifest::deserialize(&raw).map_err(D::Error::custom)?;
    if let Some(requests) = raw.get("capabilities").and_then(|v| v.as_array()) {
        for (request, capability) in requests.iter().zip(&manifest.capabilities) {
            let known = serde_json::to_value(capability).map_err(D::Error::custom)?;
            if request
                .as_object()
                .is_none_or(|fields| fields.keys().any(|k| known.get(k).is_none()))
            {
                return Err(D::Error::custom("invalid field in a module capability"));
            }
        }
    }
    Ok(manifest)
}

/// The host commits to this selection in `module.init`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Init {
    #[serde(flatten)]
    pub selected: Offer,
    pub host: HostInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Incompatible {
    #[error("This module requires protocol major {module}. Bruk offers major {host}.")]
    Protocol { host: u16, module: u16 },
    #[error(transparent)]
    Api(#[from] ApiVersionMismatch),
    #[error("The module needs a feature that the two peers do not both offer.")]
    Feature,
    #[error("The module's startup declaration differs from the reviewed package.")]
    Declaration,
}

impl Offer {
    /// Compute the same selection in the host (before and after launch) and
    /// in the SDK. Host order is canonical, regardless of module order.
    pub fn negotiate(&self, module: &Hello) -> Result<Self, Incompatible> {
        if self.protocol.major != module.protocol.major {
            return Err(Incompatible::Protocol {
                host: self.protocol.major,
                module: module.protocol.major,
            });
        }
        self.api_version
            .check_supports(module.manifest.api_version)?;
        let features: Vec<_> = self
            .features
            .iter()
            .filter(|f| module.features.contains(f))
            .cloned()
            .collect();
        for list in [&module.features, &module.required_features, &self.features] {
            let mut seen = std::collections::BTreeSet::new();
            if list.iter().any(|f| f.trim().is_empty() || !seen.insert(f)) {
                return Err(Incompatible::Feature);
            }
        }
        if let Some(decl) = &module.manifest.contributions.secret_provider
            && (decl.validate().is_err()
                || module.manifest.api_version < ApiVersion::new(0, 11)
                || !module
                    .required_features
                    .iter()
                    .any(|f| f == provider::FEATURE))
        {
            return Err(Incompatible::Feature);
        }
        if let Some(decl) = module.manifest.contributions.exporter
            && decl.supports_logs()
            && (module.manifest.api_version < ApiVersion::new(0, 8)
                || !module.required_features.iter().any(|f| f == decl.feature()))
        {
            return Err(Incompatible::Feature);
        }
        if module.manifest.contributions.artifact_exporter.is_some()
            && !module
                .required_features
                .iter()
                .any(|feature| feature == factory_module_api::artifact::FEATURE)
        {
            return Err(Incompatible::Feature);
        }
        if !module
            .required_features
            .iter()
            .all(|f| features.contains(f))
        {
            return Err(Incompatible::Feature);
        }
        Ok(Self {
            protocol: ProtocolVersion {
                major: self.protocol.major,
                minor: self.protocol.minor.min(module.protocol.minor),
            },
            api_version: module.manifest.api_version,
            features,
        })
    }

    pub fn verify(&self, reviewed: &Hello, live: &Hello) -> Result<Self, Incompatible> {
        let selection = self.negotiate(live)?;
        if reviewed != live {
            return Err(Incompatible::Declaration);
        }
        Ok(selection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::ModuleId;

    fn hello() -> Hello {
        Hello {
            protocol: PROTOCOL,
            manifest: ModuleManifest::new(ModuleId::new("example.test").unwrap(), "Test", "2.0.0"),
            features: vec![VERIFY.into(), "future".into()],
            required_features: vec![VERIFY.into()],
        }
    }

    #[test]
    fn logs_require_explicit_selection_in_the_package_and_live_registration() {
        use factory_module_api::exporter::{Contribution, LOGS_FEATURE};
        let decl = Contribution::logs();
        let mut hello = hello();
        hello.manifest = hello.manifest.with_exporter(decl);
        hello.features.push(LOGS_FEATURE.into());
        let mut host = Offer::default();
        assert_eq!(host.negotiate(&hello), Err(Incompatible::Feature));
        hello.required_features.push(LOGS_FEATURE.into());
        let selected = host.negotiate(&hello).unwrap();
        let reg = Registration {
            exporter: Some(decl),
            ..Default::default()
        };
        assert!(reg.check(&hello.manifest, &selected).is_ok());
        host.features.retain(|f| f != LOGS_FEATURE);
        assert_eq!(host.negotiate(&hello), Err(Incompatible::Feature));
        assert!(reg.check(&hello.manifest, &host).is_err());
    }

    #[test]
    fn selects_the_shared_minor_and_features_independently_of_the_api() {
        let mut module = hello();
        module.protocol.minor = 3;
        module.manifest.api_version = ApiVersion::new(0, 4);
        let host = Offer::default();
        let selection = host.negotiate(&module).unwrap();
        assert_eq!(selection.protocol, PROTOCOL);
        assert_eq!(selection.api_version, module.manifest.api_version);
        assert_eq!(selection.features, [VERIFY]);

        module.required_features.push("future".into());
        assert_eq!(host.negotiate(&module), Err(Incompatible::Feature));
        module.manifest.api_version.minor = API_VERSION.minor + 1;
        assert!(matches!(host.negotiate(&module), Err(Incompatible::Api(_))));
        module.protocol.major += 1;
        assert!(matches!(
            host.negotiate(&module),
            Err(Incompatible::Protocol { .. })
        ));
    }

    #[test]
    fn ignores_new_metadata_but_rejects_unknown_grants_and_changed_declarations() {
        let reviewed = hello();
        let mut value = serde_json::to_value(&reviewed).unwrap();
        value["future"] = true.into();
        let mut live: Hello = serde_json::from_value(value.clone()).unwrap();
        let host = Offer::default();
        assert!(host.verify(&reviewed, &live).is_ok());
        live.manifest.version = "2.1.0".into();
        assert_eq!(
            host.verify(&reviewed, &live),
            Err(Incompatible::Declaration)
        );
        value["manifest"]["capabilities"] = serde_json::json!([{"kind":"future"}]);
        assert!(serde_json::from_value::<Hello>(value.clone()).is_err());
        value["manifest"]["capabilities"] =
            serde_json::json!([{"kind":"network","host":"example.org"}]);
        assert!(serde_json::from_value::<Hello>(value).is_err());
    }
}
