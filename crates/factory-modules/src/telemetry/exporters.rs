//! Only the host can turn a contribution into a subscription. The approved
//! project and origin are immutable for the lifetime of a delivery worker.
use super::*;
use crate::{HostError, ModuleHost};
use factory_module_api::{
    CapabilityRequest, ModuleError,
    exporter::{Contribution, Destination},
};

pub fn endpoint_host(url: &str) -> Option<&str> {
    if url.len() > 2048 || url.contains(['@', '?', '#', '\\']) || !url.is_ascii() {
        return None;
    }
    let uri = url.parse::<ureq::http::Uri>().ok()?;
    let authority = uri.authority()?;
    let host = authority.host();
    if host.is_empty()
        || authority.as_str().ends_with(':')
        || (authority.as_str() != host && authority.port_u16().is_none())
        || !matches!(uri.scheme_str(), Some("https"))
            && !(uri.scheme_str() == Some("http") && matches!(host, "127.0.0.1" | "[::1]"))
    {
        return None;
    }
    let original = url.split_once("://")?.1;
    if !original.starts_with(authority.as_str())
        || uri.path().split('/').any(|s| matches!(s, ".." | "."))
    {
        return None;
    }
    Some(&original[..host.len()])
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Offer {
    pub module: String,
    pub name: String,
    pub signals: Contribution,
    pub destination: Destination,
}
impl Offer {
    pub fn allows(&self, grant: Grant) -> bool {
        (grant.traces || grant.metrics)
            && (!grant.traces || self.signals.traces)
            && (!grant.metrics || self.signals.metrics)
    }
}
impl ModuleHost {
    /// Called from a settings worker. Enabling a module alone grants no access.
    pub fn exporter_offer(&self, id: &str) -> Result<Option<Offer>, HostError> {
        let entry = self.entry(id)?;
        let Some(signals) = entry.manifest.contributions.exporter else {
            return Ok(None);
        };
        let Some(handler) = lock(&entry.running)
            .as_ref()
            .and_then(|r| r.exporter.clone())
        else {
            return Ok(None);
        };
        let Some(destination) = self.call("reading its telemetry destination", || {
            handler.destination(&entry.ctx)
        })?
        else {
            return Ok(None);
        };
        if destination.project.len() > 128
            || destination.project.is_empty()
            || destination.project.contains(char::is_control)
            || !endpoint_host(&destination.endpoint)
                .is_some_and(|host| entry.manifest.grants(CapabilityRequest::Network { host }))
        {
            return Err(ModuleError::invalid_input(
                "Check the exporter project, endpoint and network access.",
            )
            .into());
        }
        Ok(Some(Offer {
            module: id.into(),
            name: entry.manifest.name.clone(),
            signals,
            destination,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::{
        CancelToken, Capability, Module, ModuleContext, ModuleId, ModuleManifest,
        exporter::{Ack, Batch, Exporter},
    };
    struct Demo(bool);
    impl Exporter for Demo {
        fn destination(&self, _: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
            Ok(Some(Destination {
                endpoint: "https://example.com/collect".into(),
                project: "demo".into(),
            }))
        }
        fn export(&self, _: &ModuleContext, _: &Batch, _: &CancelToken) -> Ack {
            unreachable!()
        }
    }
    impl Module for Demo {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("test.export"), "Test", "1")
                .with_capability(Capability::network(["example.com"]))
                .with_exporter(Contribution {
                    version: 1,
                    traces: true,
                    metrics: false,
                    links: false,
                })
        }
        fn exporter(&self) -> Option<Arc<dyn Exporter>> {
            self.0.then(|| Arc::new(Demo(true)) as Arc<dyn Exporter>)
        }
    }
    #[test]
    fn off_by_default_and_contribution_must_match() {
        for valid in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let host = ModuleHost::start(
                crate::ModuleHostConfig::new(dir.path()),
                vec![Arc::new(Demo(valid))],
            );
            assert!(host.exporter_offer("test.export").unwrap().is_none());
            assert_eq!(host.set_module_enabled("test.export", true).is_ok(), valid);
            if valid {
                let offer = host.exporter_offer("test.export").unwrap().unwrap();
                assert!(!offer.allows(Grant {
                    metrics: true,
                    ..Grant::default()
                }));
                assert!(offer.allows(Grant {
                    traces: true,
                    ..Grant::default()
                }));
                assert!(!host.telemetry.enabled());
                host.set_module_enabled("test.export", false).unwrap();
                assert!(host.exporter_offer("test.export").unwrap().is_none());
            }
        }
    }
    #[test]
    fn reject_ambiguous_or_insecure_destinations() {
        for url in [
            "http://example.com",
            "http://localhost.attacker",
            "https://user@x",
            "https://host?api_key=x",
            "https://host:99999",
            "https://a/../b",
        ] {
            assert!(endpoint_host(url).is_none(), "{url}")
        }
        assert_eq!(
            endpoint_host("http://127.0.0.1:4318/v1/traces"),
            Some("127.0.0.1")
        );
    }
}
