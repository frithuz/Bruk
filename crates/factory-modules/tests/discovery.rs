#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use factory_module_api::{
    CancelToken, Capability, ModuleError, ModuleId, secret::SecretString, services::SettingsScope,
};
use factory_modules::{
    MemorySettings, ModuleHost, ModuleHostConfig, PickedSecrets, SettingsBackend,
    packages::ExternalState,
};

#[test]
fn disabled_packages_can_be_inspected_without_launching_them() {
    let root = tempfile::tempdir().unwrap();
    let modules = root.path().join("modules");
    let package = modules.join("external/acme.notes");
    fs::create_dir_all(package.join("bin")).unwrap();
    let metadata = package.join("module.json");
    fs::write(
        &metadata,
        include_str!("../../../protocol/1.0/examples/acme.notes/module.json"),
    )
    .unwrap();
    let executable = package.join("bin/notes");
    fs::write(&executable, "#!/bin/sh\ntouch \"$0.started\"\n").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

    let settings = Arc::new(MemorySettings::new());
    let id = ModuleId::from_static("acme.notes");
    settings.set_module_enabled(&id, false).unwrap();
    let host = ModuleHost::start(
        ModuleHostConfig::new(&modules).with_settings(settings),
        vec![],
    );
    let found = host.discover_packages();
    assert!(found.failures.is_empty());
    assert_eq!(found.packages.len(), 1);
    assert_eq!(found.packages[0].manifest().id, id);
    assert!(found.packages[0].manifest().contributions.settings_pane);
    assert!(!modules.join("acme.notes").exists());

    let alias = package.join("resources");
    std::os::unix::fs::symlink(root.path(), &alias).unwrap();
    assert_eq!(host.discover_packages().failures.len(), 1);
    fs::remove_file(alias).unwrap();

    let uppercase = package.with_file_name("ACME.NOTES");
    fs::rename(&package, &uppercase).unwrap();
    assert!(factory_modules::packages::installed(&modules, &id).is_err());
    fs::rename(uppercase, &package).unwrap();
    fs::write(metadata, b"{}").unwrap();
    let invalid = host.discover_packages();
    assert_eq!(invalid.failures.len(), 1);
    assert!(invalid.packages.is_empty());
    host.shutdown();
    assert!(!executable.with_extension("started").exists());
}

fn install_notes(modules: &Path, capabilities: &[Capability]) {
    let package = modules.join("external/acme.notes");
    fs::create_dir_all(package.join("bin")).unwrap();
    let mut metadata: serde_json::Value = serde_json::from_str(include_str!(
        "../../../protocol/1.0/examples/acme.notes/module.json"
    ))
    .unwrap();
    metadata["manifest"]["capabilities"] = serde_json::json!(capabilities);
    fs::write(package.join("module.json"), metadata.to_string()).unwrap();
    fs::copy(
        "../../protocol/1.0/examples/acme.notes/bin/notes",
        package.join("bin/notes"),
    )
    .unwrap();
}

#[test]
fn a_replacement_can_only_use_its_own_declared_and_still_approved_access() {
    let root = tempfile::tempdir().unwrap();
    let modules = root.path().join("modules");
    install_notes(&modules, &[Capability::Settings]);
    let settings = Arc::new(MemorySettings::new());
    let picks = Arc::new(Picks::default());
    let host = ModuleHost::start(
        ModuleHostConfig::new(modules)
            .with_settings(settings.clone())
            .with_picked_secrets(picks.clone()),
        vec![],
    );
    let id = ModuleId::from_static("acme.notes");
    let package = host.discover_packages().packages.remove(0);
    assert!(host.external_context(&package, CancelToken::new()).is_err());

    // A previous grant and picker choice cannot supply capabilities this version omitted.
    let state = ExternalState {
        enabled: true,
        approved: Some(vec![
            Capability::Settings,
            Capability::Storage,
            Capability::Secrets,
        ]),
    };
    settings.save_external_state(&id, Some(&state)).unwrap();
    settings
        .set_picked_secret(&id, SettingsScope::Global, "settings/key", Some("previous"))
        .unwrap();
    let disconnected = CancelToken::new();
    let ctx = host
        .external_context(&package, disconnected.clone())
        .unwrap();
    assert!(ctx.settings().load(SettingsScope::Global).is_ok());
    assert!(ctx.storage().data_dir().is_err());
    assert!(matches!(
        ctx.secrets().get_picked("previous"),
        Err(ModuleError::Denied { .. })
    ));
    assert_eq!(picks.0.load(Ordering::Relaxed), 0);
    settings.save_external_state(&id, None).unwrap();
    assert!(ctx.settings().load(SettingsScope::Global).is_err());
    disconnected.cancel();
    settings.save_external_state(&id, Some(&state)).unwrap();
    assert!(ctx.settings().load(SettingsScope::Global).is_err());
    let fresh = host.external_context(&package, CancelToken::new()).unwrap();
    assert!(fresh.settings().load(SettingsScope::Global).is_ok());
    host.shutdown();
    assert!(fresh.settings().load(SettingsScope::Global).is_err());
}

#[derive(Default)]
struct Picks(AtomicUsize);

impl PickedSecrets for Picks {
    fn resolve(&self, _id: &str) -> Result<Option<secrecy::SecretString>, String> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(Some("picked-by-user".to_owned().into()))
    }
}

#[test]
fn an_approved_external_module_cannot_pick_a_secret_by_writing_settings() {
    let root = tempfile::tempdir().unwrap();
    let modules = root.path().join("modules");
    let capabilities = vec![Capability::Settings, Capability::Secrets];
    install_notes(&modules, &capabilities);
    let settings = Arc::new(MemorySettings::new());
    let picks = Arc::new(Picks::default());
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(modules)
            .with_settings(settings.clone())
            .with_picked_secrets(picks.clone()),
        vec![],
    ));
    // Discover before approval so the test can exercise its context without launching a peer.
    host.rescan_native(|| {});
    let package = host.native_packages().remove(0).package;
    let state = ExternalState {
        enabled: true,
        approved: Some(capabilities),
    };
    settings
        .save_external_state(package.id(), Some(&state))
        .unwrap();
    let ctx = host.external_context(&package, CancelToken::new()).unwrap();
    let scope = SettingsScope::Global;
    let values = [("key".to_owned(), serde_json::json!("guessed"))].into();
    ctx.settings().save(scope, &values).unwrap();
    assert_eq!(ctx.settings().load(scope).unwrap(), values);

    let own = SecretString::new("module-owned");
    ctx.secrets().set("guessed", "Key", &own).unwrap();
    assert_eq!(ctx.secrets().get("guessed").unwrap(), Some(own));
    let denied = || {
        assert!(matches!(
            ctx.secrets().get_picked("guessed"),
            Err(ModuleError::Denied { .. })
        ))
    };
    denied();
    host.set_picked_secret(
        package.id(),
        SettingsScope::Project(1),
        "settings/key",
        Some("guessed"),
    )
    .unwrap();
    denied();
    assert_eq!(picks.0.load(Ordering::Relaxed), 0);

    host.set_picked_secret(package.id(), scope, "settings/key", Some("guessed"))
        .unwrap();
    assert_eq!(
        ctx.secrets().get_picked("guessed").unwrap(),
        Some(SecretString::new("picked-by-user"))
    );
    settings.save_external_state(package.id(), None).unwrap();
    denied();
    assert_eq!(picks.0.load(Ordering::Relaxed), 1);
}
