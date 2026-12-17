//! Trust belongs to one module ID in one profile. Never derive it from the built-in
//! on/off table, the package's location or settings writable through a module service.

use std::collections::BTreeSet;

use factory_module_api::{Capability, ModuleId, ModuleManifest, services::StorageError};

use super::{Package, PackageFailure, installed};
use crate::{ModuleHost, lock};

/// A missing approval is distinct from approval of a package with no host access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalState {
    pub approved: Option<Vec<Capability>>,
    pub enabled: bool,
}

impl ExternalState {
    /// The caller has already looked up this record by the live manifest's ID.
    pub fn allows(&self, manifest: &ModuleManifest) -> bool {
        self.enabled
            && self.approved.as_ref().is_some_and(|grants| {
                additional_access(grants, &manifest.requested_access()).is_empty()
            })
    }
}

/// A snapshot for Settings. Check again with [`ModuleHost::package_for_launch`]
/// immediately before starting a process, including on every restart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageReview {
    pub package: Package,
    pub state: Option<ExternalState>,
    /// New capabilities, newly requested hosts (empty means any), or Process
    /// with login-shell PATH if that permission was added.
    pub additional: Vec<Capability>,
}

impl PackageReview {
    pub fn needs_approval(&self) -> bool {
        !self.additional.is_empty() || self.state.as_ref().is_none_or(|s| s.approved.is_none())
    }

    pub fn can_launch(&self) -> bool {
        !self.needs_approval() && self.state.as_ref().is_some_and(|s| s.enabled)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AccessError {
    #[error(transparent)]
    Package(#[from] PackageFailure),
    #[error(
        "Bruk couldn't read or save module approval. Check this profile's settings database and try again. {0}"
    )]
    Storage(#[from] StorageError),
    #[error("Review and approve access for `{0}` in Settings › Modules before starting it.")]
    ApprovalRequired(ModuleId),
    #[error("Turn on `{0}` in Settings › Modules before starting it.")]
    Disabled(ModuleId),
    #[error("The request or approval for `{0}` changed. Review the package again.")]
    ReviewChanged(ModuleId),
    #[error("{0}")]
    Busy(String),
    #[error("Bruk's modules have shut down.")]
    ShutDown,
}

impl ModuleHost {
    /// Inspect the current package and the host's decision without running it.
    pub fn review_package(&self, id: &ModuleId) -> Result<PackageReview, AccessError> {
        if self.is_shut_down() {
            return Err(AccessError::ShutDown);
        }
        let package = installed(&self.shared.modules_dir, id)?;
        let state = self.shared.settings.external_state(id)?;
        let approved = state
            .as_ref()
            .and_then(|s| s.approved.as_deref())
            .unwrap_or_default();
        let additional = additional_access(approved, &package.manifest().requested_access());
        Ok(PackageReview {
            package,
            state,
            additional,
        })
    }

    /// Validate the installation and reload the decision for every launch.
    pub fn package_for_launch(&self, id: &ModuleId) -> Result<Package, AccessError> {
        let review = self.review_package(id)?;
        if review.needs_approval() {
            return Err(AccessError::ApprovalRequired(id.clone()));
        }
        if !review.can_launch() {
            return Err(AccessError::Disabled(id.clone()));
        }
        Ok(review.package)
    }

    /// Approve the complete request. Approving an update never turns a module back on.
    pub fn approve_package(&self, review: &PackageReview) -> Result<(), AccessError> {
        let _changes = lock(&self.registry.changes);
        let _guard = lock(&self.toggling);
        let current = self.check_review(review)?;
        let state = ExternalState {
            approved: Some(current.package.manifest().requested_access().into_owned()),
            enabled: current
                .state
                .is_none_or(|s| s.approved.is_none() || s.enabled),
        };
        self.shared
            .settings
            .save_external_state(current.package.id(), Some(&state))?;
        Ok(())
    }

    /// Declining a broader update leaves the previous grants and on/off choice
    /// intact. They still exclude this replacement even after a restart.
    pub fn decline_package(&self, review: &PackageReview) -> Result<(), AccessError> {
        let _changes = lock(&self.registry.changes);
        let _guard = lock(&self.toggling);
        let current = self.check_review(review)?;
        if current.state.is_none() {
            let state = ExternalState {
                approved: None,
                enabled: false,
            };
            self.shared
                .settings
                .save_external_state(current.package.id(), Some(&state))?;
        }
        Ok(())
    }

    // Never commit consent from an old dialog to another profile, a different
    // request, or over a more recent choice made in another window.
    fn check_review(&self, review: &PackageReview) -> Result<PackageReview, AccessError> {
        let id = review.package.id();
        let current = self.review_package(id)?;
        if current.package != review.package
            || current.state != review.state
            || !current.needs_approval()
        {
            return Err(AccessError::ReviewChanged(id.clone()));
        }
        Ok(current)
    }

    /// Enable only a currently approved installation. Disabling works even
    /// after a package was damaged or manually removed.
    pub fn set_package_enabled(&self, id: &ModuleId, enabled: bool) -> Result<(), AccessError> {
        let _changes = lock(&self.registry.changes);
        if !enabled {
            self.withdraw_native(id).map_err(AccessError::Busy)?;
        }
        let _guard = lock(&self.toggling);
        if self.is_shut_down() {
            return Err(AccessError::ShutDown);
        }
        let mut state = self
            .shared
            .settings
            .external_state(id)?
            .ok_or_else(|| AccessError::ApprovalRequired(id.clone()))?;
        state.enabled = enabled;
        if enabled && !state.allows(installed(&self.shared.modules_dir, id)?.manifest()) {
            return Err(AccessError::ApprovalRequired(id.clone()));
        }
        self.shared.settings.save_external_state(id, Some(&state))?;
        Ok(())
    }

    /// Forget trust and enablement, leaving module settings and data alone.
    /// Works even if the package or the old approval is unreadable.
    pub fn revoke_package(&self, id: &ModuleId) -> Result<(), AccessError> {
        let _changes = lock(&self.registry.changes);
        self.withdraw_native(id).map_err(AccessError::Busy)?;
        let _guard = lock(&self.toggling);
        if self.is_shut_down() {
            return Err(AccessError::ShutDown);
        }
        self.forget_exporter_grant(id)?;
        self.forget_package_state(id)?;
        Ok(())
    }
}

// Multiple declarations grant the union of their permissions, as in
// Capability::granted. Keep an unrestricted host list distinct from no network.
#[derive(Default)]
struct Effective {
    simple: Vec<Capability>,
    process: Option<bool>,
    any_host: bool,
    hosts: BTreeSet<String>,
}

impl Effective {
    fn from_capabilities(capabilities: &[Capability]) -> Self {
        let mut access = Self::default();
        for capability in capabilities {
            match capability {
                Capability::Network { hosts } => {
                    access.any_host |= hosts.is_empty();
                    access
                        .hosts
                        .extend(hosts.iter().map(|host| host.to_ascii_lowercase()));
                }
                Capability::Process {
                    allow_login_shell_path,
                } => {
                    *access.process.get_or_insert(false) |= allow_login_shell_path;
                }
                other if !access.simple.contains(other) => access.simple.push(other.clone()),
                _ => {}
            }
        }
        access
    }
}

fn additional_access(approved: &[Capability], requested: &[Capability]) -> Vec<Capability> {
    // Most live calls use the unchanged manifest. Avoid building any sets then.
    if requested.is_empty() || approved == requested {
        return Vec::new();
    }
    let approved = Effective::from_capabilities(approved);
    let requested = Effective::from_capabilities(requested);
    let mut added = requested.simple;
    added.retain(|c| !approved.simple.contains(c));
    if let Some(allow_login_shell_path) = requested.process
        && (approved.process.is_none()
            || (allow_login_shell_path && approved.process == Some(false)))
    {
        added.push(Capability::Process {
            allow_login_shell_path,
        });
    }
    if !approved.any_host {
        if requested.any_host {
            added.push(Capability::Network { hosts: vec![] });
        } else {
            let hosts: Vec<_> = requested
                .hosts
                .difference(&approved.hosts)
                .cloned()
                .collect();
            if !hosts.is_empty() {
                added.push(Capability::Network { hosts });
            }
        }
    }
    added
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, sync::Arc};

    use serde_json::{Value, json};
    use tempfile::tempdir;

    use super::*;
    use crate::{ModuleHostConfig, SettingsBackend, SqliteSettings};

    fn install(modules: &Path, capabilities: &[Capability]) -> ModuleId {
        let id = ModuleId::from_static("acme.notes");
        let dir = modules.join("external").join(id.as_str());
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::copy(
            "../../protocol/1.0/examples/acme.notes/bin/notes",
            dir.join("bin/notes"),
        )
        .unwrap();
        let mut file: Value = serde_json::from_str(include_str!(
            "../../../../protocol/1.0/examples/acme.notes/module.json"
        ))
        .unwrap();
        file["manifest"]["capabilities"] = json!(capabilities);
        fs::write(dir.join("module.json"), file.to_string()).unwrap();
        id
    }

    #[test]
    fn first_install_needs_consent_even_with_no_host_services() {
        let dir = tempdir().unwrap();
        let id = install(dir.path(), &[]);
        let host = ModuleHost::start(ModuleHostConfig::new(dir.path()), vec![]);
        let review = host.review_package(&id).unwrap();
        assert!(review.needs_approval());
        assert!(review.state.is_none());
        assert!(!review.can_launch());
        assert!(host.set_package_enabled(&id, true).is_err());
        host.decline_package(&review).unwrap();
        let declined = host.review_package(&id).unwrap();
        assert!(declined.needs_approval());
        assert!(host.package_for_launch(&id).is_err());
        assert!(host.set_package_enabled(&id, true).is_err());
        host.approve_package(&declined).unwrap();
        assert!(host.package_for_launch(&id).is_ok());
        host.revoke_package(&id).unwrap();
        assert_eq!(host.review_package(&id).unwrap(), review);
        assert!(matches!(
            host.package_for_launch(&id),
            Err(AccessError::ApprovalRequired(_))
        ));
    }

    #[test]
    fn consent_cannot_move_to_a_new_request_or_another_profile() {
        let dir = tempdir().unwrap();
        let id = install(dir.path(), &[Capability::Settings]);
        let host = ModuleHost::start(ModuleHostConfig::new(dir.path()), vec![]);
        let review = host.review_package(&id).unwrap();
        let other = tempdir().unwrap();
        install(other.path(), &[Capability::Settings]);
        let second = ModuleHost::start(ModuleHostConfig::new(other.path()), vec![]);
        assert!(matches!(
            second.approve_package(&review),
            Err(AccessError::ReviewChanged(_))
        ));

        let path = review.package.directory.join("module.json");
        let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        file["manifest"]["name"] = json!("A different module");
        fs::write(path, file.to_string()).unwrap();
        assert!(matches!(
            host.approve_package(&review),
            Err(AccessError::ReviewChanged(_))
        ));

        install(dir.path(), &[Capability::Settings, Capability::Secrets]);
        assert!(matches!(
            host.approve_package(&review),
            Err(AccessError::ReviewChanged(_))
        ));
        let current = host.review_package(&id).unwrap();
        assert!(current.state.is_none());
        assert_eq!(
            current.additional,
            [Capability::Settings, Capability::Secrets]
        );
        host.approve_package(&current).unwrap();
        assert!(host.package_for_launch(&id).is_ok());
        assert!(second.package_for_launch(&id).is_err());
    }

    #[test]
    fn replacements_compare_the_effective_request_and_preserve_the_switch() {
        let dir = tempdir().unwrap();
        let id = install(
            dir.path(),
            &[
                Capability::network(["A.test", "b.test"]),
                Capability::process(),
                Capability::Storage,
            ],
        );
        let host = ModuleHost::start(ModuleHostConfig::new(dir.path()), vec![]);
        host.approve_package(&host.review_package(&id).unwrap())
            .unwrap();
        let original = host.package_for_launch(&id).unwrap();
        let path = original.directory.join("module.json");
        let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        file["manifest"]["version"] = json!("2.0.0");
        file["manifest"]["author"] = json!("Another publisher");
        fs::write(&path, file.to_string()).unwrap();
        fs::write(original.executable, "#!/bin/sh\nexit 0\n").unwrap();
        assert_eq!(
            host.package_for_launch(&id).unwrap().manifest().version,
            "2.0.0"
        );

        install(
            dir.path(),
            &[
                Capability::Storage,
                Capability::process(),
                Capability::network(["B.test"]),
                Capability::network(["a.test", "a.test"]),
            ],
        );
        assert!(host.package_for_launch(&id).is_ok());
        install(dir.path(), &[Capability::network(["b.test"])]);
        assert!(host.package_for_launch(&id).is_ok());
        let granted = host.review_package(&id).unwrap().state;
        install(
            dir.path(),
            &[
                Capability::network(["B.test", "c.test"]),
                Capability::process_with_login_shell_path(),
                Capability::Notifications,
            ],
        );
        let review = host.review_package(&id).unwrap();
        assert_eq!(
            review.additional,
            [
                Capability::Notifications,
                Capability::process_with_login_shell_path(),
                Capability::network(["c.test"]),
            ]
        );
        host.decline_package(&review).unwrap();
        assert_eq!(host.review_package(&id).unwrap().state, granted);
        assert!(host.package_for_launch(&id).is_err());
        assert!(host.set_package_enabled(&id, true).is_err());
        host.set_package_enabled(&id, false).unwrap();
        assert!(matches!(
            host.approve_package(&review),
            Err(AccessError::ReviewChanged(_))
        ));
        host.approve_package(&host.review_package(&id).unwrap())
            .unwrap();
        let current = host.review_package(&id).unwrap();
        assert_eq!(
            current.state.unwrap().approved.unwrap(),
            current.package.manifest().capabilities
        );
        assert!(matches!(
            host.package_for_launch(&id),
            Err(AccessError::Disabled(_))
        ));
        install(dir.path(), &[Capability::process()]);
        assert!(matches!(
            host.package_for_launch(&id),
            Err(AccessError::Disabled(_))
        ));
        host.set_package_enabled(&id, true).unwrap();
        assert!(host.package_for_launch(&id).is_ok());
    }

    #[test]
    fn any_host_and_login_shell_path_are_each_an_expansion_on_their_own() {
        let any = Capability::Network { hosts: vec![] };
        let limited = Capability::network(["a.test"]);
        let process = Capability::process();
        let login = Capability::process_with_login_shell_path();
        for (narrow, wide) in [(limited, any), (process, login)] {
            let broader = [wide.clone(), narrow.clone()];
            let narrower = [narrow];
            assert_eq!(additional_access(&narrower, &broader), [wide]);
            assert!(additional_access(&broader, &narrower).is_empty());
        }
    }

    #[test]
    fn approving_lookup_never_grants_writes_or_reconciliation() {
        use factory_module_api::secret_provider::{Operation::*, ProviderDescriptor};
        let manifest = |extra| {
            ModuleManifest::new(ModuleId::from_static("example.vault"), "Vault", "1")
                .with_secret_provider(ProviderDescriptor::new([Stores, Read, Find, extra], true))
        };
        let initial = manifest(Find);
        let state = ExternalState {
            approved: Some(initial.requested_access().into_owned()),
            enabled: true,
        };
        assert!(state.allows(&initial));
        for operation in [Create, Replace, Delete, Status] {
            assert!(!state.allows(&manifest(operation)));
            assert_eq!(
                additional_access(
                    state.approved.as_ref().unwrap(),
                    &manifest(operation).requested_access()
                ),
                [Capability::SecretProvider { operation }]
            );
        }
        let forged = initial.with_capability(Capability::SecretProvider { operation: Delete });
        assert!(forged.validate().is_err());
    }

    #[test]
    fn database_failure_blocks_launch_and_new_consent() {
        let dir = tempdir().unwrap();
        let id = install(dir.path(), &[Capability::Settings]);
        let db = Arc::new(SqliteSettings::open_in_memory().unwrap());
        let host = ModuleHost::start(
            ModuleHostConfig::new(dir.path()).with_settings(db.clone()),
            vec![],
        );
        let review = host.review_package(&id).unwrap();
        host.approve_package(&review).unwrap();
        assert!(host.package_for_launch(&id).is_ok());
        db.close();
        assert!(matches!(
            host.package_for_launch(&id),
            Err(AccessError::Storage(_))
        ));
        assert!(matches!(
            host.approve_package(&review),
            Err(AccessError::Storage(_))
        ));
        assert!(host.set_package_enabled(&id, true).is_err());
    }
}
