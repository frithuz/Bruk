use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

use factory_types::ChildOutput;
use tempfile::TempDir;

const FOLDER: &str = "Bruk export";
const VERSION: &str = "44cd73af-caa6-46e0-940e-233f15401c17";
const OMITTED: &str = "00cd73af-caa6-46e0-940e-233f15401c17";
const REFERENCE: &str = "original:44cd73af-caa6-46e0-940e-233f15401c17:sha256:3301a407c2dd1665ce10293387c8f609497a7d23deeb8ad1655e930aee57cc43";

struct Fixture(TempDir);

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join(FOLDER);
        fs::create_dir(&folder).unwrap();
        fs::write(
            folder.join("manifest.jsonl"),
            include_bytes!("manifest.jsonl"),
        )
        .unwrap();
        fs::write(
            folder.join("COMPLETE"),
            "38f159117c0273f3a0f35fc4e4178728369c8da6691317ee7d8992255bbdab91\n",
        )
        .unwrap();
        fs::write(folder.join(format!("{VERSION}.bin")), b"revised plan").unwrap();
        Self(root)
    }

    fn run(&self, args: &[&str], status: i32) -> ChildOutput {
        let root = self.0.path();
        let home = root.join("unused home");
        let output = super::command()
            .args(args.iter().copied())
            .env_clear()
            .env("PATH", "")
            .env("HOME", &home)
            .env("CFFIXED_USER_HOME", &home)
            .env("BRUK_HOME", &home)
            .current_dir(root)
            .timeout(Duration::from_secs(10))
            .run()
            .unwrap();
        assert!(!output.output_incomplete);
        assert_eq!(
            output.status.code(),
            Some(status),
            "{args:?}: {}",
            output.stderr_text()
        );
        assert!(!home.exists(), "created profile for {args:?}");
        assert!(!root.join("executed").exists(), "ran legacy verifier");
        if status == 0 {
            assert!(output.stderr.is_empty(), "{}", output.stderr_text());
        } else {
            assert!(output.stdout.is_empty(), "{}", output.stdout_text());
        }
        output
    }
}

#[test]
fn current_and_legacy_exports_report_omissions_and_matching_originals() {
    let fixture = Fixture::new();
    let legacy = fixture.0.path().join(FOLDER).join("verify.py");
    let summary = "Verified 1 files · 1 omitted\n";
    for with_script in [false, true] {
        if with_script {
            fs::write(&legacy, "#!/bin/sh\n: > executed\n").unwrap();
            fs::set_permissions(&legacy, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(
            fixture.run(&[FOLDER], 0).stdout_text(),
            format!("{OMITTED} omitted\n{summary}")
        );
        for args in [
            &[FOLDER, "--reference", REFERENCE][..],
            &[&format!("--reference={REFERENCE}"), FOLDER],
        ] {
            assert_eq!(
                fixture.run(args, 0).stdout_text(),
                format!(
                    "{OMITTED} omitted\nMatched original version {VERSION} and SHA-256 digest\n{summary}"
                )
            );
        }
    }
}

#[test]
fn reference_and_integrity_failures_never_print_a_report() {
    let fixture = Fixture::new();
    for mismatch in [
        REFERENCE.replace("3301", "3302"),
        REFERENCE.replace(VERSION, OMITTED),
        REFERENCE.replace("44cd", "11cd"),
    ] {
        assert_eq!(
            fixture
                .run(&[FOLDER, "--reference", &mismatch], 1)
                .stderr_text(),
            "Verification failed. no original file matches both the referenced version and digest\n"
        );
    }
    for invalid in ["", "bad", &REFERENCE.replace("original", "transformed")] {
        assert_eq!(
            fixture
                .run(&["--reference", invalid, FOLDER], 1)
                .stderr_text(),
            "Verification failed. expected an original version and SHA-256 reference\n"
        );
    }
    let file = format!("{VERSION}.bin");
    fs::write(fixture.0.path().join(FOLDER).join(&file), b"revised Plan").unwrap();
    assert_eq!(
        fixture
            .run(&[FOLDER, "--reference", REFERENCE], 1)
            .stderr_text(),
        format!("Verification failed. modified file {file}\n")
    );
}

#[test]
fn missing_linked_and_unexpected_files_are_rejected() {
    let fixture = Fixture::new();
    let folder = fixture.0.path().join(FOLDER);
    let name = format!("{VERSION}.bin");
    let file = folder.join(&name);
    let outside = fixture.0.path().join("outside");
    fs::rename(&file, &outside).unwrap();
    assert_eq!(
        fixture.run(&[FOLDER], 1).stderr_text(),
        format!("Verification failed. missing or unreadable {name}\n")
    );
    std::os::unix::fs::symlink(&outside, &file).unwrap();
    assert_eq!(
        fixture.run(&[FOLDER], 1).stderr_text(),
        "Verification failed. package contains a link or non-regular file\n"
    );
    fs::remove_file(&file).unwrap();
    fs::rename(outside, file).unwrap();
    fs::write(folder.join("unexpected"), []).unwrap();
    assert_eq!(
        fixture.run(&[FOLDER], 1).stderr_text(),
        "Verification failed. unexpected file in package\n"
    );
}

#[test]
fn interrupted_and_modified_manifests_are_rejected() {
    let fixture = Fixture::new();
    let folder = fixture.0.path().join(FOLDER);
    let incomplete = folder.join("INCOMPLETE");
    fs::write(&incomplete, []).unwrap();
    let message = "Verification failed. incomplete package\n";
    assert_eq!(fixture.run(&[FOLDER], 1).stderr_text(), message);
    fs::remove_file(incomplete).unwrap();
    let manifest = folder.join("manifest.jsonl");
    fs::write(
        &manifest,
        format!(" {}", fs::read_to_string(&manifest).unwrap()),
    )
    .unwrap();
    assert_eq!(
        fixture.run(&[FOLDER], 1).stderr_text(),
        "Verification failed. manifest digest mismatch\n"
    );
    fs::remove_file(folder.join("COMPLETE")).unwrap();
    assert_eq!(fixture.run(&[FOLDER], 1).stderr_text(), message);
}

#[test]
fn unsupported_invocations_fail_with_usage() {
    let fixture = Fixture::new();
    let help = fixture.run(&["--help"], 0).stdout;
    assert!(help.starts_with(b"Usage: Bruk verify <folder>"));
    for args in [
        &[][..],
        &[FOLDER, FOLDER],
        &[FOLDER, "--help"],
        &[FOLDER, "--unsupported"],
        &[FOLDER, "--reference"],
        &["--reference", REFERENCE],
        &[FOLDER, "--reference", REFERENCE, "--reference", REFERENCE],
    ] {
        assert_eq!(fixture.run(args, 2).stderr, help, "{args:?}");
    }
}
