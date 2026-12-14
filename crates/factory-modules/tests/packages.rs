#![cfg(unix)]

use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use factory_module_api::{CancelToken, ModuleId, services::SettingsScope};
use factory_modules::{MemorySettings, ModuleHost, ModuleHostConfig, SettingsBackend};
use serde_json::{Value, json};
use tempfile::tempdir;
use zip::{ZipWriter, write::SimpleFileOptions};

const EXAMPLE: &str = "../../protocol/1.0/examples/acme.notes";
const ID: &str = "acme.notes";

fn manifest(id: &str, version: &str) -> Value {
    let mut file: Value = serde_json::from_str(include_str!(
        "../../../protocol/1.0/examples/acme.notes/module.json"
    ))
    .unwrap();
    file["manifest"]["version"] = json!(version);
    file["manifest"]["id"] = json!(id);
    file
}

fn archive(parent: &Path, prefix: &str, manifest: &Value) -> PathBuf {
    let path = parent.join("update.zip");
    let mut zip = ZipWriter::new(File::create(&path).unwrap());
    let options = SimpleFileOptions::default().unix_permissions(0o644);
    zip.start_file(format!("{prefix}module.json"), options)
        .unwrap();
    zip.write_all(manifest.to_string().as_bytes()).unwrap();
    zip.start_file(
        format!("{prefix}bin/notes"),
        options.unix_permissions(0o755),
    )
    .unwrap();
    zip.write_all(b"#!/bin/sh\ntouch \"$0.started\"\n").unwrap();
    zip.start_file(format!("{prefix}assets/paper.txt"), options)
        .unwrap();
    zip.write_all(b"contents").unwrap();
    zip.finish().unwrap();
    path
}

#[test]
fn updates_preserve_the_off_choice_and_uninstall_only_forgets_this_grant() {
    let temp = tempdir().unwrap();
    let modules = temp.path().join("modules");
    let settings = Arc::new(MemorySettings::new());
    let host = ModuleHost::start(
        ModuleHostConfig::new(&modules).with_settings(settings.clone()),
        vec![],
    );
    let cancel = CancelToken::new();
    let installed = host.install_package(Path::new(EXAMPLE), &cancel).unwrap();
    let id = installed.id();
    assert!(host.install_package(Path::new(EXAMPLE), &cancel).is_err());
    host.approve_package(&host.review_package(id).unwrap())
        .unwrap();
    host.set_package_enabled(id, false).unwrap();
    let choice = settings.external_state(id).unwrap();
    let values = [("note".into(), json!("Retained"))].into_iter().collect();
    settings.save(id, SettingsScope::Global, &values).unwrap();
    let data = modules.join(ID).join("data");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("paper"), b"draft").unwrap();

    let other = archive(temp.path(), "", &manifest("acme.other", "1.0"));
    let other = host.install_package(&other, &cancel).unwrap();
    host.approve_package(&host.review_package(other.id()).unwrap())
        .unwrap();
    let update = archive(temp.path(), "acme.notes/", &manifest(ID, "2.0.0"));
    let updated = host.replace_package(id, &update, &cancel).unwrap();
    assert_eq!(updated.manifest().version, "2.0.0");
    assert_eq!(updated.directory, installed.directory);
    assert!(!updated.executable.with_extension("started").exists());
    assert_ne!(
        updated.executable.metadata().unwrap().permissions().mode() & 0o111,
        0
    );
    assert_eq!(
        fs::read(updated.directory.join("assets/paper.txt")).unwrap(),
        b"contents"
    );
    assert_eq!(settings.external_state(id).unwrap(), choice);
    assert!(!host.review_package(id).unwrap().can_launch());
    assert!(!host.review_package(id).unwrap().needs_approval());

    let mut broader = manifest(ID, "2.1");
    broader["manifest"]["capabilities"] = json!([{"kind":"settings"},{"kind":"storage"}]);
    host.replace_package(id, &archive(temp.path(), "", &broader), &cancel)
        .unwrap();
    assert!(host.review_package(id).unwrap().needs_approval());
    assert_eq!(settings.external_state(id).unwrap(), choice);

    host.uninstall_package(id).unwrap();
    assert!(!installed.directory.exists());
    assert!(settings.external_state(id).unwrap().is_none());
    assert_eq!(settings.load(id, SettingsScope::Global).unwrap(), values);
    assert_eq!(fs::read(data.join("paper")).unwrap(), b"draft");
    assert!(host.package_for_launch(other.id()).is_ok());
    assert!(!host.forget_missing_package(other.id()).unwrap());
    fs::remove_dir_all(&other.directory).unwrap();
    assert!(host.discover_packages().packages.is_empty());
    assert!(host.forget_missing_package(other.id()).unwrap());
    assert!(settings.external_state(other.id()).unwrap().is_none());
    host.shutdown();
}

#[test]
fn failed_staging_and_wrong_id_never_displace_the_installed_package() {
    let temp = tempdir().unwrap();
    let modules = temp.path().join("modules");
    let host = ModuleHost::start(ModuleHostConfig::new(&modules), vec![]);
    let cancel = CancelToken::new();
    let original = host.install_package(Path::new(EXAMPLE), &cancel).unwrap();
    let id = original.id();
    host.approve_package(&host.review_package(id).unwrap())
        .unwrap();
    for metadata in [
        json!({}),
        manifest(ID, ""),
        manifest("acme.other", "1"),
        manifest("bruk.github", "1"),
    ] {
        let bad = archive(temp.path(), "", &metadata);
        assert!(host.replace_package(id, &bad, &cancel).is_err());
        assert_eq!(host.package_for_launch(id).unwrap(), original);
    }
    let update = archive(temp.path(), "", &manifest(ID, "2.0"));
    let interrupted = CancelToken::new();
    interrupted.cancel();
    assert!(host.replace_package(id, &update, &interrupted).is_err());
    File::options()
        .write(true)
        .open(&update)
        .unwrap()
        .set_len(80)
        .unwrap();
    assert!(host.replace_package(id, &update, &cancel).is_err());
    assert_eq!(host.package_for_launch(id).unwrap(), original);
    let found = host.discover_packages();
    assert_eq!(found.packages.len(), 1);
    assert!(found.failures.is_empty());
    host.shutdown();
}

#[test]
fn removing_an_invalid_alias_leaves_its_target_intact() {
    let temp = tempdir().unwrap();
    let modules = temp.path().join("modules");
    let host = ModuleHost::start(ModuleHostConfig::new(&modules), vec![]);
    let original = host
        .install_package(Path::new(EXAMPLE), &CancelToken::new())
        .unwrap();
    let alias = modules.join("external/acme.alias");
    std::os::unix::fs::symlink(&original.directory, &alias).unwrap();
    let failure = host.discover_packages().failures.remove(0);
    host.uninstall_invalid_package(&failure).unwrap();
    assert!(!alias.exists());
    assert!(original.executable.exists());
    assert!(host.review_package(&ModuleId::from_static(ID)).is_ok());
    host.shutdown();
}

#[test]
fn a_failed_approval_write_restores_the_package_on_uninstall() {
    let temp = tempdir().unwrap();
    let settings = Arc::new(factory_modules::SqliteSettings::open_in_memory().unwrap());
    let host = ModuleHost::start(
        ModuleHostConfig::new(temp.path()).with_settings(settings.clone()),
        vec![],
    );
    let package = host
        .install_package(Path::new(EXAMPLE), &CancelToken::new())
        .unwrap();
    host.approve_package(&host.review_package(package.id()).unwrap())
        .unwrap();
    settings.close();
    assert!(host.uninstall_package(package.id()).is_err());
    assert!(package.executable.exists());
    assert_eq!(host.discover_packages().packages, [package]);
    host.shutdown();
}

#[test]
fn an_unrelated_directory_at_the_selected_path_is_never_overwritten() {
    let root = tempdir().unwrap();
    let host = ModuleHost::start(ModuleHostConfig::new(root.path()), vec![]);
    let dir = root.path().join("external").join(ID);
    fs::create_dir_all(&dir).unwrap();
    let unrelated = dir.join("module.json");
    let original = manifest("acme.other", "1").to_string();
    fs::write(&unrelated, &original).unwrap();
    let cancel = CancelToken::new();
    assert!(host.install_package(Path::new(EXAMPLE), &cancel).is_err());
    assert!(
        host.replace_package(&ModuleId::from_static(ID), Path::new(EXAMPLE), &cancel)
            .is_err()
    );
    assert_eq!(fs::read_to_string(unrelated).unwrap(), original);
    host.shutdown();
}
