#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, sync::Arc};

use factory_module_api::ModuleId;
use factory_modules::{MemorySettings, ModuleHost, ModuleHostConfig, SettingsBackend};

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

#[test]
fn a_replacement_can_only_use_its_own_declared_and_still_approved_access() {
    use factory_module_api::{CancelToken, Capability, services::SettingsScope};
    use factory_modules::packages::ExternalState;

    let root = tempfile::tempdir().unwrap();
    let modules = root.path().join("modules");
    let package = modules.join("external/acme.notes");
    fs::create_dir_all(package.join("bin")).unwrap();
    fs::write(
        package.join("module.json"),
        include_str!("../../../protocol/1.0/examples/acme.notes/module.json"),
    )
    .unwrap();
    fs::copy(
        "../../protocol/1.0/examples/acme.notes/bin/notes",
        package.join("bin/notes"),
    )
    .unwrap();
    let settings = Arc::new(MemorySettings::new());
    let host = ModuleHost::start(
        ModuleHostConfig::new(modules).with_settings(settings.clone()),
        vec![],
    );
    let id = ModuleId::from_static("acme.notes");
    let package = host.discover_packages().packages.remove(0);
    assert!(host.external_context(&package, CancelToken::new()).is_err());

    // The previous version also requested storage. Retaining trust does
    // not let its replacement use the omitted capability.
    let state = ExternalState {
        enabled: true,
        approved: Some(vec![Capability::Settings, Capability::Storage]),
    };
    settings.save_external_state(&id, Some(&state)).unwrap();
    let disconnected = CancelToken::new();
    let ctx = host
        .external_context(&package, disconnected.clone())
        .unwrap();
    assert!(ctx.settings().load(SettingsScope::Global).is_ok());
    assert!(ctx.storage().data_dir().is_err());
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
