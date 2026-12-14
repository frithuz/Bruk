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
