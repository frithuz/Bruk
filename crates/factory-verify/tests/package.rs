use std::{
    fs,
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixListener,
    },
    path::PathBuf,
};

use factory_verify::{VerifyError, verify};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const VERSION: &str = "44cd73af-caa6-46e0-940e-233f15401c17";
const OTHER: &str = "00cd73af-caa6-46e0-940e-233f15401c17";
const APPROVED: &[u8] = b"revised plan";
const REFERENCE: &str = "original:44cd73af-caa6-46e0-940e-233f15401c17:sha256:3301a407c2dd1665ce10293387c8f609497a7d23deeb8ad1655e930aee57cc43";

struct Package {
    temp: TempDir,
    folder: PathBuf,
}

impl Package {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("Bruk export");
        fs::create_dir(&folder).unwrap();
        Self { temp, folder }
    }

    fn include(&self, version: &str, data: &[u8]) -> Value {
        let name = format!("{version}.bin");
        fs::write(self.folder.join(&name), data).unwrap();
        json!({
            "manifest_version": 1, "version_id": version,
            "availability":"exported", "file":name, "representation":"original",
            "byte_count":data.len(), "sha256":hex::encode(Sha256::digest(data)),
            "review_refs":[OTHER], "media_type":"text/plain", "schema_version":null
        })
    }

    fn seal(&self, manifest: &[u8]) {
        fs::write(self.folder.join("manifest.jsonl"), manifest).unwrap();
        let marker = format!("{}\n", hex::encode(Sha256::digest(manifest)));
        fs::write(self.folder.join("COMPLETE"), marker).unwrap();
    }

    fn save(&self, entries: &[Value]) {
        let mut manifest = Vec::new();
        for entry in entries {
            serde_json::to_writer(&mut manifest, entry).unwrap();
            manifest.push(b'\n');
        }
        self.seal(&manifest);
    }

    fn approved() -> Self {
        let package = Self::new();
        package.save(&[package.include(VERSION, APPROVED)]);
        package
    }
}

fn omission(version: &str, state: &str) -> Value {
    json!({
        "manifest_version": 1, "version_id":version, "availability":state,
        "file":null, "representation":null,
        "byte_count":APPROVED.len(), "sha256":hex::encode(Sha256::digest(APPROVED))
    })
}

#[test]
fn only_the_referenced_original_matches() {
    let package = Package::new();
    let mut original = package.include(VERSION, APPROVED);
    for optional in ["review_refs", "media_type", "schema_version"] {
        original.as_object_mut().unwrap().remove(optional);
    }
    package.save(&[original]);
    let folder = &package.folder;
    let report = verify(folder, Some(REFERENCE)).unwrap();
    assert_eq!(report.matched.as_deref(), Some(VERSION));
    assert_eq!(report.files, 1);
    assert_eq!(
        verify(folder, Some(&REFERENCE.replace(VERSION, OTHER))),
        Err(VerifyError::NoMatch)
    );

    // Replacing the entire export, including the commit marker, cannot change
    // the independent reference. Splitting its fields across rows also fails.
    let earlier = package.include(VERSION, b"earlier plan");
    package.save(std::slice::from_ref(&earlier));
    verify(folder, None).unwrap();
    assert_eq!(verify(folder, Some(REFERENCE)), Err(VerifyError::NoMatch));
    package.save(&[earlier, package.include(OTHER, APPROVED)]);
    verify(folder, None).unwrap();
    assert_eq!(verify(folder, Some(REFERENCE)), Err(VerifyError::NoMatch));
    fs::remove_file(folder.join(format!("{OTHER}.bin"))).unwrap();

    let mut transformed = package.include(VERSION, APPROVED);
    transformed["representation"] = json!("transformed");
    package.save(&[transformed]);
    assert_eq!(
        verify(folder, Some(REFERENCE)),
        Err(VerifyError::InvalidFile(1))
    );
    fs::remove_file(folder.join(format!("{VERSION}.bin"))).unwrap();
    for state in ["omitted", "unavailable", "expired"] {
        package.save(&[omission(VERSION, state)]);
        let report = verify(folder, None).unwrap();
        assert_eq!(
            report.to_string(),
            format!("{VERSION} {state}\nVerified 0 files · 1 omitted")
        );
        assert_eq!(verify(folder, Some(REFERENCE)), Err(VerifyError::NoMatch));
    }
}

#[test]
fn malformed_references_are_never_treated_as_optional() {
    let package = Package::approved();
    for value in [
        String::new(),
        format!("{REFERENCE}\n"),
        format!(" {REFERENCE}"),
        REFERENCE.to_ascii_uppercase(),
        REFERENCE.replace("original", "transformed"),
        REFERENCE.replace("sha256", "sha1"),
        REFERENCE.replace(VERSION, "version"),
        REFERENCE.replace("44cd", "44CD"),
        REFERENCE.replace("3301", "330G"),
        REFERENCE[..REFERENCE.len() - 1].into(),
        format!("{REFERENCE}:extra"),
    ] {
        assert_eq!(
            verify(&package.folder, Some(&value)),
            Err(VerifyError::InvalidReference),
            "{value}"
        );
    }
}

#[test]
fn legacy_scripts_and_executable_payloads_are_inert() {
    let package = Package::new();
    let marker = package.temp.path().join("executed");
    let script = format!("#!/bin/sh\ntouch '{}'\n", marker.display());
    let original = package.include(VERSION, script.as_bytes());
    let folder = &package.folder;
    fs::set_permissions(
        folder.join(format!("{VERSION}.bin")),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    package.save(&[original, omission(OTHER, "omitted")]);
    let clean = verify(folder, None).unwrap();
    let legacy = folder.join("verify.py");
    fs::write(&legacy, script).unwrap();
    fs::set_permissions(&legacy, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(folder.join(".DS_Store"), [0, 1, 2]).unwrap();
    assert_eq!(verify(folder, None).unwrap(), clean);
    fs::write(legacy, [0xff, 0, 0xff]).unwrap();
    assert_eq!(verify(folder, None).unwrap(), clean);
    assert!(!marker.exists());
}

#[test]
fn all_bytes_are_bound_even_after_a_reference_matches() {
    let package = Package::new();
    let folder = &package.folder;
    let mut data = vec![0; 131_077];
    let name = format!("{OTHER}.bin");
    package.save(&[
        package.include(VERSION, APPROVED),
        package.include(OTHER, &data),
    ]);
    assert_eq!(verify(folder, Some(REFERENCE)).unwrap().files, 2);
    *data.last_mut().unwrap() = 0xff;
    fs::write(folder.join(&name), &data).unwrap();
    assert_eq!(
        verify(folder, Some(REFERENCE)),
        Err(VerifyError::Modified(name.clone()))
    );
    fs::write(folder.join(&name), []).unwrap();
    assert_eq!(
        verify(folder, None),
        Err(VerifyError::Modified(name.clone()))
    );
    fs::remove_file(folder.join(&name)).unwrap();
    assert_eq!(verify(folder, None), Err(VerifyError::Missing(name)));
}

#[test]
fn interrupted_exports_and_invalid_commit_markers_fail() {
    let package = Package::approved();
    let folder = &package.folder;
    let manifest = folder.join("manifest.jsonl");
    let marker = folder.join("COMPLETE");
    let saved = fs::read(&manifest).unwrap();
    let valid = fs::read(&marker).unwrap();
    fs::write(folder.join("INCOMPLETE"), "").unwrap();
    assert_eq!(verify(folder, None), Err(VerifyError::Incomplete));
    fs::remove_file(folder.join("INCOMPLETE")).unwrap();
    fs::remove_file(&marker).unwrap();
    assert_eq!(verify(folder, None), Err(VerifyError::Incomplete));
    for bad in [
        vec![],
        valid[..64].to_vec(),
        [valid.as_slice(), b"\n"].concat(),
        vec![b'1'; 65],
    ] {
        fs::write(&marker, bad).unwrap();
        assert_eq!(verify(folder, None), Err(VerifyError::ManifestDigest));
    }
    fs::write(marker, valid).unwrap();
    fs::write(&manifest, [b" ", saved.as_slice()].concat()).unwrap();
    assert_eq!(verify(folder, None), Err(VerifyError::ManifestDigest));
    fs::remove_file(&manifest).unwrap();
    assert_eq!(
        verify(folder, None),
        Err(VerifyError::Missing("manifest.jsonl".into()))
    );
    for bad in [&b""[..], &saved[..saved.len() - 1]] {
        package.seal(bad);
        assert_eq!(verify(folder, None), Err(VerifyError::Truncated));
    }
}

#[test]
fn invalid_utf8_in_ignored_metadata_fails_even_with_a_matching_marker() {
    let package = Package::new();
    let entry = package.include(VERSION, APPROVED);
    let mut manifest = format!("{entry}\n").into_bytes();
    let media = manifest
        .windows(b"text/plain".len())
        .position(|part| part == b"text/plain")
        .unwrap();
    manifest[media] = 0xff;
    package.seal(&manifest);
    assert_eq!(
        verify(&package.folder, None),
        Err(VerifyError::InvalidRecord(1))
    );
}

#[test]
fn rejects_malformed_records_duplicate_versions_and_false_omissions() {
    let package = Package::new();
    let folder = &package.folder;
    let entry = omission(VERSION, "expired");
    package.save(&[entry.clone(), omission(VERSION, "omitted")]);
    assert_eq!(verify(folder, None), Err(VerifyError::InvalidVersion(2)));
    for (key, value) in [
        ("version_id", json!(VERSION.to_uppercase())),
        ("version_id", json!("../version")),
        ("manifest_version", json!(2)),
        ("manifest_version", json!(true)),
        ("availability", json!("lost")),
        ("file", json!("copy.bin")),
        ("representation", json!("original")),
        ("sha256", json!("invalid")),
        ("byte_count", json!(-1)),
        ("byte_count", json!(false)),
    ] {
        let mut changed = entry.clone();
        changed[key] = value;
        package.save(&[changed]);
        assert!(verify(folder, None).is_err(), "accepted {key}");
    }
    for key in [
        "file",
        "representation",
        "version_id",
        "sha256",
        "byte_count",
    ] {
        let mut changed = entry.clone();
        changed.as_object_mut().unwrap().remove(key);
        package.save(&[changed]);
        assert!(verify(folder, None).is_err(), "missing {key}");
    }
    let array = json!([
        1,
        VERSION,
        "expired",
        null,
        null,
        APPROVED.len(),
        entry["sha256"]
    ]);
    for raw in [
        "\n".into(),
        "{\n".into(),
        format!("{array}\n"),
        format!(r#"{{"file":null,{}"#, &entry.to_string()[1..]) + "\n",
    ] {
        package.seal(raw.as_bytes());
        assert_eq!(verify(folder, None), Err(VerifyError::InvalidRecord(1)));
    }
    package.save(&[entry]);
    fs::write(folder.join(format!("{VERSION}.bin")), APPROVED).unwrap();
    assert_eq!(verify(folder, None), Err(VerifyError::UnexpectedFile));
}

#[test]
fn file_paths_are_derived_only_from_the_canonical_version() {
    let package = Package::new();
    let folder = &package.folder;
    let mut original = package.include(VERSION, APPROVED);
    let name = format!("{VERSION}.bin");
    for bad in [
        format!("./{name}"),
        format!("nested/{name}"),
        format!("../{name}"),
        folder.join(&name).display().to_string(),
        format!("{OTHER}.bin"),
        "verify.py".into(),
    ] {
        original["file"] = json!(bad);
        package.save(std::slice::from_ref(&original));
        assert_eq!(
            verify(folder, None),
            Err(VerifyError::InvalidFile(1)),
            "{bad}"
        );
    }
    original["file"] = json!(name);
    for count in [0, APPROVED.len() + 1] {
        original["byte_count"] = json!(count);
        package.save(std::slice::from_ref(&original));
        assert_eq!(
            verify(folder, None),
            Err(VerifyError::Modified(name.clone()))
        );
    }
}

#[test]
fn rejects_linked_directories_and_every_linked_file_including_legacy_data() {
    let package = Package::approved();
    let folder = &package.folder;
    let outside = package.temp.path().join("outside");
    symlink(folder, &outside).unwrap();
    for path in [outside.clone(), outside.join(""), outside.join(".")] {
        assert_eq!(verify(&path, None), Err(VerifyError::Directory));
    }
    fs::remove_file(&outside).unwrap();
    for name in [
        "manifest.jsonl",
        "COMPLETE",
        &format!("{VERSION}.bin"),
        "verify.py",
        ".DS_Store",
    ] {
        let path = folder.join(name);
        if !path.exists() {
            fs::write(&path, []).unwrap();
        }
        fs::rename(&path, &outside).unwrap();
        symlink(&outside, &path).unwrap();
        assert_eq!(
            verify(folder, None),
            Err(VerifyError::UnsafeFile),
            "link {name}"
        );
        fs::remove_file(&path).unwrap();
        fs::hard_link(&outside, &path).unwrap();
        assert_eq!(
            verify(folder, None),
            Err(VerifyError::UnsafeFile),
            "hard link {name}"
        );
        fs::remove_file(&outside).unwrap();
    }
}

#[test]
fn unexpected_files_directories_and_special_files_fail() {
    let package = Package::approved();
    let folder = &package.folder;
    fs::write(folder.join("private-note"), "secret").unwrap();
    assert_eq!(verify(folder, None), Err(VerifyError::UnexpectedFile));
    fs::remove_file(folder.join("private-note")).unwrap();
    fs::create_dir(folder.join("verify.py")).unwrap();
    assert_eq!(verify(folder, None), Err(VerifyError::UnsafeFile));
    fs::remove_dir(folder.join("verify.py")).unwrap();
    let _socket = UnixListener::bind(folder.join("verify.py")).unwrap();
    assert_eq!(verify(folder, None), Err(VerifyError::UnsafeFile));
}
