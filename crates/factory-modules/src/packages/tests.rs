use super::*;
use serde_json::{Value, json};
use tempfile::tempdir;

const EXAMPLE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../protocol/1.0/examples/acme.notes"
);

#[test]
fn published_package_matches_its_static_hello() {
    let package = inspect(Path::new(EXAMPLE)).unwrap();
    assert_eq!(package.id().as_str(), "acme.notes");
    assert_eq!(package.executable, package.directory.join("bin/notes"));
    let response: Value = serde_json::from_str(include_str!(
        "../../../../protocol/1.0/examples/hello-result.json"
    ))
    .unwrap();
    assert_eq!(
        package.hello,
        serde_json::from_value::<Hello>(response["result"].clone()).unwrap()
    );
}

fn package(modules: &Path, name: &str, id: &str) -> PathBuf {
    let dir = modules.join(EXTERNAL_DIR).join(name);
    fs::create_dir_all(dir.join("bin")).unwrap();
    let mut file: Value = serde_json::from_str(include_str!(
        "../../../../protocol/1.0/examples/acme.notes/module.json"
    ))
    .unwrap();
    file["manifest"]["id"] = json!(id);
    write_manifest(&dir, &file);
    fs::copy(Path::new(EXAMPLE).join("bin/notes"), dir.join("bin/notes")).unwrap();
    dir
}

fn write_manifest(directory: &Path, file: &Value) {
    fs::write(
        directory.join("module.json"),
        serde_json::to_vec(file).unwrap(),
    )
    .unwrap();
}

#[test]
fn discovery_is_profile_local_and_isolates_duplicates_and_invalid_packages() {
    let home = tempdir().unwrap();
    let modules = home.path().join("modules");
    let missing = discover(&modules);
    assert!(missing.packages.is_empty() && missing.failures.is_empty());
    assert!(!modules.exists());

    package(&modules, "z.module", "z.module");
    package(&modules, "a.copy", "z.module");
    package(&modules, "wrong", "different");
    let other = package(&modules, "b.module", "b.module");
    fs::write(other.join("icon.svg"), b"<svg/>").unwrap();
    fs::create_dir(other.join("resources")).unwrap();
    fs::write(modules.join("external/.DS_Store"), b"").unwrap();
    fs::create_dir(modules.join("external/empty")).unwrap();
    fs::create_dir_all(modules.join("b.module/data")).unwrap();
    package(&home.path().join("repo"), "unrelated", "unrelated");

    let found = discover(&modules);
    let ids: Vec<_> = found.packages.iter().map(|p| p.id().as_str()).collect();
    assert_eq!(ids, ["b.module", "z.module"]);
    assert_eq!(found.failures.len(), 3);
    for (failure, (name, reason)) in found.failures.iter().zip([
        ("a.copy", "Duplicate module ID"),
        ("empty", "module.json"),
        ("wrong", "directory name"),
    ]) {
        assert_eq!(failure.path, modules.join(EXTERNAL_DIR).join(name));
        assert!(failure.reason.contains(reason), "{failure}");
    }
}

#[test]
fn external_storage_and_builtin_ids_are_reserved() {
    let modules = tempdir().unwrap();
    for id in std::iter::once(EXTERNAL_DIR).chain(BUILTIN_MODULE_IDS.iter().copied()) {
        let dir = package(modules.path(), id, id);
        let error = inspect(&dir).unwrap_err();
        assert!(error.reason.contains("reserve"), "{error}");
    }
}

#[test]
fn revalidation_checks_current_manifest_and_compatibility_even_without_rescan() {
    let modules = tempdir().unwrap();
    let dir = package(modules.path(), "acme.notes", "acme.notes");
    let id = ModuleId::from_static("acme.notes");
    let path = dir.join("module.json");
    let file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let original = installed(modules.path(), &id).unwrap();

    for (field, invalid) in [
        ("/manifest/id", json!("../bad")),
        ("/manifest/name", json!("")),
        ("/manifest/version", json!("   ")),
        ("/manifest/version", json!("1.0.0\nSpoof")),
        ("/manifest/api_version/major", json!(42)),
        ("/protocol/major", json!(42)),
        ("/features", json!(["foo", "foo"])),
        ("/features", json!([" "])),
        ("/required_features", json!(["missing"])),
        ("/manifest/capabilities", json!([{"kind":"future"}])),
        (
            "/manifest/capabilities",
            json!([{"kind":"network","host":["a.test"]}]),
        ),
        (
            "/manifest/capabilities",
            json!([{"kind":"network","hosts":["https://bad"]}]),
        ),
        (
            "/manifest/contributions",
            json!({"step_types":["one","one"]}),
        ),
        (
            "/manifest/contributions",
            json!({"menu_items":[{"menu":"project","command":"missing"}]}),
        ),
    ] {
        let mut changed = file.clone();
        *changed.pointer_mut(field).unwrap() = invalid;
        write_manifest(&dir, &changed);
        assert!(installed(modules.path(), &id).is_err(), "{changed}");
    }
    let mut updated = file;
    updated["manifest"]["version"] = json!("2.0.0");
    write_manifest(&dir, &updated);
    assert_ne!(installed(modules.path(), &id).unwrap(), original);
    fs::remove_dir_all(dir).unwrap();
    assert!(installed(modules.path(), &id).is_err());
    assert!(discover(modules.path()).packages.is_empty());
}

#[test]
fn malformed_or_unbounded_manifests_are_not_packages() {
    let modules = tempdir().unwrap();
    let dir = package(modules.path(), "a", "a");
    let path = dir.join("module.json");
    fs::write(&path, b"{").unwrap();
    assert!(inspect(&dir).unwrap_err().reason.contains("module.json"));
    fs::File::create(&path)
        .unwrap()
        .set_len(MAX_MANIFEST_BYTES + 1)
        .unwrap();
    assert!(inspect(&dir).unwrap_err().reason.contains("8 MiB"));
    fs::remove_file(&path).unwrap();
    fs::create_dir(path).unwrap();
    assert!(inspect(&dir).is_err());
}

#[test]
fn executable_must_be_a_regular_file_with_an_unambiguous_relative_path() {
    let modules = tempdir().unwrap();
    let dir = package(modules.path(), "acme.notes", "acme.notes");
    let mut file: Value =
        serde_json::from_slice(&fs::read(dir.join("module.json")).unwrap()).unwrap();
    for path in [
        "",
        ".",
        "..",
        "bin/../bin/notes",
        "./bin/notes",
        "bin/./notes",
        "bin//notes",
        "bin/notes/",
        "bin",
        "bin/missing",
        "bin/notes\0",
        r"bin\notes",
        "C:/bin/notes",
        dir.join("bin/notes").to_str().unwrap(),
    ] {
        file["entrypoint"] = json!(path);
        write_manifest(&dir, &file);
        assert!(inspect(&dir).is_err(), "accepted {path:?}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file["entrypoint"] = json!("bin/notes");
        write_manifest(&dir, &file);
        fs::set_permissions(dir.join("bin/notes"), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(inspect(&dir).unwrap_err().reason.contains("not executable"));
    }
}

#[cfg(unix)]
#[test]
fn discovery_and_launch_checks_reject_aliases_at_every_level() {
    use std::os::unix::fs::symlink;

    for part in [
        "modules",
        "modules/external",
        "modules/external/a",
        "modules/external/a/module.json",
        "modules/external/a/bin",
        "modules/external/a/bin/notes",
    ] {
        let home = tempdir().unwrap();
        let modules = home.path().join("modules");
        package(&modules, "a", "a");
        let outside = home.path().join("outside");
        let alias = home.path().join(part);
        fs::rename(&alias, &outside).unwrap();
        symlink(&outside, &alias).unwrap();
        let found = discover(&modules);
        assert!(found.packages.is_empty(), "followed {part}");
        assert_eq!(found.failures.len(), 1, "{part}");
        assert!(
            installed(&modules, &ModuleId::from_static("a")).is_err(),
            "{part}"
        );
    }
}
