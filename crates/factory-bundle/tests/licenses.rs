//! The real verifier against small, isolated substitutes for a packaged app.
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

use factory_types::{ChildCommand, ChildOutput};

const NOTICES: &str = include_str!("fixtures/notices.txt");

const SYNTAXES: &str = "
====
Syntax definitions and themes
Embedded in two-face 4.5.6
====

Covers Rust syntax
";

const BOM: &str = r#"{"bomFormat":"CycloneDX","specVersion":"1.6","metadata":{"component":{"version":"1.2.3"}},
           "components":[{"name":"nsh-macos-app","version":"1.2.3"}]}"#;

const PRINT: &str = r#"
[ "$#" = 1 ] || exit 30
[ "$HOME" = "$CFFIXED_USER_HOME" ] && [ "$PWD" = "$HOME" ] || exit 31
[ "$BRUK_HOME" = "$HOME/Data" ] || exit 32
echo "$HOME" >> "$0.homes"
case "$1" in
  license) cat "$0.notices" ;;
  sbom) cat "$0.sbom" ;;
  *) exit 33 ;;
esac
"#;

struct Fixture {
    temp: tempfile::TempDir,
    exe: PathBuf,
    published: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let exe = temp.path().join("Bruk Test");
        let published = temp.path().join("release.cdx.json");
        let fixture = Self {
            temp,
            exe,
            published,
        };
        fixture.script(PRINT);
        fixture.outputs(NOTICES, BOM);
        fixture
    }

    fn script(&self, body: &str) {
        fs::write(&self.exe, format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(&self.exe, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn outputs(&self, notices: &str, bom: &str) {
        fs::write(self.exe.with_extension("notices"), notices).unwrap();
        fs::write(self.exe.with_extension("sbom"), bom).unwrap();
    }

    fn run(&self, timeout: &str) -> ChildOutput {
        ChildCommand::new(env!("CARGO_BIN_EXE_factory-bundle"))
            .arg("licenses")
            .arg(&self.exe)
            .arg(timeout)
            .current_dir(self.temp.path())
            .env("RELEASE_VERSION", "1.2.3")
            .env("BRUK_RELEASE_SBOM", "release.cdx.json")
            .env("BRUK_HOME", self.temp.path().join("real home"))
            .timeout(Duration::from_secs(10))
            .run()
            .unwrap()
    }

    fn rejects(&self, timeout: &str, error: &str) {
        let output = self.run(timeout);
        assert_eq!(
            output.status.code(),
            Some(1),
            "expected {error}, got {output:?}"
        );
        assert!(
            output.stderr_text().contains(error),
            "expected {error}, got {}",
            output.stderr_text()
        );
        assert!(!self.published.exists());
    }
}

#[test]
fn exports_original_bytes_after_both_commands_in_separate_homes() {
    let app = Fixture::new();
    let original = format!("  {BOM}\r\n");
    let notices = NOTICES.replace(
        "serde 4.5.6, nsh-macos-app\n1.2.3",
        "nsh-macos-app 1.2.3, serde 4.5.6",
    );
    app.outputs(&notices, &original);
    let output = app.run("2.5");
    assert!(output.success(), "{}", output.stderr_text());
    assert!(
        output
            .stdout_text()
            .contains("prints the licenses of what it ships")
    );
    assert_eq!(fs::read(&app.published).unwrap(), original.as_bytes());
    let homes = fs::read_to_string(app.exe.with_extension("homes")).unwrap();
    let homes = homes.lines().map(PathBuf::from).collect::<Vec<_>>();
    assert_eq!(homes.len(), 2);
    assert_ne!(homes[0], homes[1]);
    assert!(homes.iter().all(|home| !home.exists()));
}

#[test]
fn bad_reports_never_reach_the_release_directory() {
    let app = Fixture::new();
    for (bom, diagnostic) in [
        (String::new(), "invalid CycloneDX JSON"),
        (format!("log line\n{BOM}"), "invalid CycloneDX JSON"),
        (BOM.replace("CycloneDX", "other"), "expected a CycloneDX"),
        (BOM.replace("1.6", ""), "expected a CycloneDX"),
        (
            BOM.replace("nsh-macos-app", "factory-desktop"),
            "doesn't list nsh-macos-app",
        ),
        (
            BOM.replacen("1.2.3", "0.0.0", 1),
            "doesn't identify release 1.2.3",
        ),
        (
            BOM.replace("1.2.3", "0.0.0"),
            "doesn't identify release 1.2.3",
        ),
        (
            BOM.replace("\"version\":\"1.2.3\"}", "\"version\":123}"),
            "invalid CycloneDX JSON",
        ),
        (
            BOM.replace(
                "\"components\":[",
                "\"components\":[{\"name\":\"two-face\"},",
            ),
            "missing two-face notices",
        ),
        (
            BOM.replace(
                "nsh-macos-app\",\"version\":\"1.2.3",
                "nsh-macos-app\",\"version\":\"0.1.0",
            ),
            "disagree on the packaged runner",
        ),
    ] {
        app.outputs(NOTICES, &bom);
        app.rejects("5", diagnostic);
    }
}

#[test]
fn rejects_positional_arrays_in_place_of_objects() {
    use serde_json::{Value, json};

    let app = Fixture::new();
    let report: Value = serde_json::from_str(BOM).unwrap();
    for (pointer, array) in [
        (
            "",
            json!(["CycloneDX", "1.6", report["metadata"], report["components"]]),
        ),
        ("/metadata", json!([report["metadata"]["component"]])),
        ("/metadata/component", json!(["1.2.3"])),
        ("/components/0", json!(["nsh-macos-app", "1.2.3"])),
    ] {
        let mut bad = report.clone();
        *bad.pointer_mut(pointer).unwrap() = array;
        app.outputs(NOTICES, &bad.to_string());
        app.rejects("5", "invalid CycloneDX JSON");
    }
}

#[test]
fn requires_fonts_rust_and_the_packaged_runner() {
    let app = Fixture::new();
    for (bad, diagnostic) in [
        (
            "Used by nsh-macos-app 1.2.3\n".into(),
            "doesn't print the Atkinson Hyperlegible fonts' license",
        ),
        (
            NOTICES.replace("SIL Open Font License", "Other"),
            "fonts' license",
        ),
        (
            NOTICES.replace(
                "Built into Bruk by rustc 1.2.3 (abcdef012 2026-01-01)\n====\n\n\
                 The Rust Standard Library is dual-licensed under Apache 2.0 and MIT terms.",
                "====\n\nThis build of Bruk was made without the Rust standard library's notices: \
                 rustc 1.2.3 has no COPYRIGHT-library.html",
            ),
            "doesn't print the Rust standard library's notices",
        ),
        (
            format!(
                "{}This build of Bruk was made without the list of its Rust crates and their \
                 licenses: cargo-about isn't installed\n",
                NOTICES.split_once("====\nMIT").unwrap().0,
            ),
            "built without the list of its crates",
        ),
        (
            NOTICES.replace("nsh-macos-app", "nsh-platform-macos"),
            "doesn't list nsh-macos-app",
        ),
        (
            NOTICES.replace("nsh-macos-app", "not-nsh-macos-app"),
            "doesn't list nsh-macos-app",
        ),
    ] {
        app.outputs(&bad, BOM);
        app.rejects("5", diagnostic);
    }
}

#[test]
fn embedded_notices_are_required_only_for_the_listed_crate() {
    let app = Fixture::new();
    let listed = NOTICES.replace("serde", "two-face");
    app.outputs(&listed, BOM);
    app.rejects("5", "licenses of the syntax definitions");
    app.outputs(&(listed + SYNTAXES), BOM);
    assert!(app.run("5").success());
    app.outputs(&NOTICES.replace("serde", "not-two-face"), BOM);
    assert!(app.run("5").success());
}

#[test]
fn reports_command_errors_and_missing_executables() {
    let app = Fixture::new();
    app.rejects("soon", "'soon' isn't a number of seconds to wait");
    app.script("echo \"unknown argument $1\" >&2; exit 2");
    app.rejects("5", "license exited with 2: unknown argument license");
    app.script(&format!("{PRINT}\nif [ \"$1\" = sbom ]; then exit 7; fi"));
    app.rejects("5", "sbom exited with 7");
    fs::remove_file(&app.exe).unwrap();
    app.rejects("5", "no executable at");
}
