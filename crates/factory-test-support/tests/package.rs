//! Exercise the real CLI without starting a second Cargo build under the test
//! runner. The fixture describes a target directory and artifact layout Cargo
//! may choose independently of both workspaces' defaults.
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    time::Duration,
};

use factory_test_support::package_example;
use factory_types::ChildCommand;
use serde_json::json;
use zip::{CompressionMethod, ZipArchive};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/native-module")
}

fn executable(path: &Path, contents: &[u8]) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o751)).unwrap();
}

fn command(root: &Path, example: &str) -> ChildCommand {
    let cargo = root.join("fake cargo");
    executable(
        &cargo,
        br#"#!/bin/bash
set -eu
[[ "$PWD" -ef "$EXAMPLE_WORKSPACE" && -f Cargo.lock ]]
[[ "$*" == "build --locked --offline --example $EXAMPLE --message-format=json-render-diagnostics" ]]
cat "$CARGO_TARGET_DIR/events"
"#,
    );
    ChildCommand::new(env!("CARGO_BIN_EXE_module-package"))
        .current_dir(root)
        .env("CARGO", cargo)
        .env("EXAMPLE_WORKSPACE", workspace())
        .env("EXAMPLE", example)
        .env("CARGO_TARGET_DIR", root.join("custom target"))
        .timeout(Duration::from_secs(10))
}

#[test]
fn the_folder_and_zip_match_the_sources_and_cargo_artifact_for_each_example() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let target = root.join("custom target");
    fs::create_dir(&target).unwrap();
    let binary = target.join("artifact with spaces");
    let parent = root.join("new folder");
    for example in ["greeting", "relay", "archive", "themes", "vault"] {
        executable(&binary, format!("#!/bin/sh\necho {example}\n").as_bytes());
        let messages = [
            json!({"reason":"compiler-artifact","target":{"name":"other","kind":["example"]},"executable":"/unused"}),
            json!({"reason":"compiler-artifact","target":{"name":example,"kind":["lib"]},"executable":"/unused"}),
            json!({"reason":"compiler-artifact","target":{"name":example,"kind":["example"]},"executable":binary}),
            json!({"reason":"build-finished","success":true}),
        ];
        let events = messages
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(target.join("events"), events).unwrap();
        let cmd = command(root, example);
        let result = match example {
            "greeting" => cmd.arg(&parent),
            "themes" => cmd.arg(&parent).args(["--example", example]),
            _ => cmd.args(["--example", example]).arg(&parent),
        }
        .run()
        .unwrap();
        assert!(result.success(), "{example}: {}", result.stderr_text());
        let folder = parent.join(format!("acme.{example}"));
        let zip = parent.join(format!("acme.{example}.zip"));
        assert_eq!(
            result.stdout_text(),
            format!("{}\n{}\n", folder.display(), zip.display())
        );
        let mut archive = ZipArchive::new(File::open(&zip).unwrap()).unwrap();
        let mut files = vec!["module.json".to_owned(), format!("bin/{example}")];
        if example == "greeting" {
            files.push("resources/greeting.txt".to_owned());
        }
        assert_eq!(archive.len(), files.len());
        for relative in files {
            let source = if relative.starts_with("bin/") {
                binary.clone()
            } else {
                workspace().join(example).join(&relative)
            };
            let original = fs::read(&source).unwrap();
            let mode = source.metadata().unwrap().permissions().mode() & 0o777;
            let copy = folder.join(&relative);
            assert_eq!(fs::read(&copy).unwrap(), original, "{copy:?}");
            assert_eq!(copy.metadata().unwrap().permissions().mode() & 0o777, mode);
            let mut member = archive.by_name(&relative).unwrap();
            assert_eq!(member.compression(), CompressionMethod::Deflated);
            assert_eq!(member.unix_mode().unwrap() & 0o777, mode);
            let mut bytes = Vec::new();
            member.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, original, "{relative}");
        }
    }
}

#[test]
fn neither_output_can_replace_an_existing_path_or_dangling_link() {
    for target in ["acme.greeting", "acme.greeting.zip"] {
        for kind in ["file", "directory", "dangling"] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join(target);
            match kind {
                "file" => fs::write(&path, "keep").unwrap(),
                "directory" => fs::create_dir(&path).unwrap(),
                _ => symlink("missing", &path).unwrap(),
            }
            let error = package_example("greeting", tmp.path()).err().unwrap();
            assert_eq!(
                error.to_string(),
                format!("Refusing to overwrite {}", path.display())
            );
            assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
            match kind {
                "file" => assert_eq!(fs::read_to_string(path).unwrap(), "keep"),
                "directory" => assert_eq!(fs::read_dir(path).unwrap().count(), 0),
                _ => assert_eq!(path.read_link().unwrap(), Path::new("missing")),
            }
        }
    }
}

#[test]
fn unknown_examples_and_bad_artifact_messages_leave_no_partial_outputs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let target = root.join("custom target");
    fs::create_dir(&target).unwrap();
    for (name, events, diagnostic) in [
        ("../bad", "", "unknown standalone example"),
        (
            "relay",
            "{}",
            "Cargo did not report the relay example executable",
        ),
        ("vault", "invalid", "invalid Cargo message"),
    ] {
        fs::write(target.join("events"), events).unwrap();
        let result = command(root, name)
            .args(["--example", name, "out"])
            .run()
            .unwrap();
        assert!(!result.success());
        assert!(
            result.stderr_text().contains(diagnostic),
            "{name}: {}",
            result.stderr_text()
        );
        assert!(!root.join("out").exists());
    }
}
