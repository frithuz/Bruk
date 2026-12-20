//! Package the public SDK examples without adding build tools to their workspace.
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use factory_types::ChildCommand;
use serde_json::Value;
use tempfile::NamedTempFile;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

pub struct Package {
    pub folder: PathBuf,
    pub zip: PathBuf,
}

/// Resolve the artifact from Cargo's output. In particular, neither the target
/// directory nor the target triple is necessarily the checkout's default.
fn artifacts(workspace: &Path, args: &[&str]) -> Result<Vec<Value>> {
    let command = ChildCommand::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .arg("build")
        .args(args.iter().copied())
        .arg("--message-format=json-render-diagnostics")
        .current_dir(workspace);
    let output = crate::process::capture(command, Duration::from_secs(300), |_, _| Ok(()))?;
    ensure!(
        output.success() && !output.output_incomplete,
        "could not build standalone modules ({}): {}",
        output.status,
        output.stderr_text()
    );
    output
        .stdout
        .split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).context("invalid Cargo message"))
        .collect()
}

fn executable(workspace: &Path, events: &[Value], name: &str, kind: &str) -> Result<PathBuf> {
    for event in events {
        if event["reason"] == "compiler-artifact"
            && event["target"]["name"] == name
            && event["target"]["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|k| k == kind))
            && let Some(path) = event["executable"].as_str()
        {
            let binary = workspace.join(path);
            let meta = fs::metadata(&binary).with_context(|| binary.display().to_string())?;
            ensure!(
                meta.is_file() && meta.permissions().mode() & 0o111 != 0,
                "expected an executable at {}",
                binary.display()
            );
            return Ok(binary);
        }
    }
    bail!("Cargo did not report the {name} {kind} executable")
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/native-module")
}

fn check_cancelled() -> Result<()> {
    ensure!(
        !crate::interrupt::cancelled(),
        "module preparation cancelled"
    );
    Ok(())
}

/// Build the independent workspace once for both the SDK host and conformance
/// tests. Publish only a complete set inside the pipeline's fresh scratch dir.
pub fn prepare_native_modules(destination: &Path) -> Result<()> {
    let workspace = workspace();
    let events = artifacts(&workspace, &["--frozen", "--bins", "--examples"])?;
    ensure!(
        events
            .last()
            .is_some_and(|event| event["reason"] == "build-finished" && event["success"] == true),
        "incomplete Cargo build"
    );
    let staging = tempfile::tempdir_in(destination.parent().context("missing output parent")?)?;
    for (name, kind) in [("notes", "bin"), ("probe", "example")] {
        check_cancelled()?;
        let source = executable(&workspace, &events, name, kind)?;
        fs::copy(source, staging.path().join(name))?;
    }
    for name in ["greeting", "relay", "vault", "archive"] {
        package(name, staging.path(), || {
            executable(&workspace, &events, name, "example")
        })?;
    }
    check_cancelled()?;
    ensure!(
        !destination.try_exists()?,
        "expected a fresh output directory"
    );
    fs::rename(staging.path(), destination)?;
    Ok(())
}

/// Produce both installable variants, preserving the files and Unix modes in
/// each. Reserve the directory exclusively and publish the ZIP without replacing
/// any pre-existing output, including dangling links.
pub fn package_example(example: &str, parent: &Path) -> Result<Package> {
    package(example, parent, || {
        let workspace = workspace();
        let events = artifacts(&workspace, &["--locked", "--offline", "--example", example])?;
        executable(&workspace, &events, example, "example")
    })
}

fn package(
    example: &str,
    parent: &Path,
    build: impl FnOnce() -> Result<PathBuf>,
) -> Result<Package> {
    ensure!(
        matches!(
            example,
            "greeting" | "relay" | "archive" | "themes" | "vault"
        ),
        "unknown standalone example: {example}"
    );
    let folder = parent.join(format!("acme.{example}"));
    let zip = parent.join(format!("acme.{example}.zip"));
    for target in [&folder, &zip] {
        match target.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => bail!("Refusing to overwrite {}", target.display()),
        }
    }

    let source = workspace().join(example);
    let binary = build()?;
    let entrypoint = format!("bin/{example}");
    let mut files = vec![
        ("module.json", source.join("module.json")),
        (&entrypoint, binary),
    ];
    if example == "greeting" {
        files.push((
            "resources/greeting.txt",
            source.join("resources/greeting.txt"),
        ));
    }

    fs::create_dir_all(parent)?;
    fs::create_dir(&folder)?;
    let write = || -> Result<()> {
        let mut archive = ZipWriter::new(NamedTempFile::new_in(parent)?);
        let mut buffer = vec![0; 64 * 1024];
        for (relative, original) in files {
            check_cancelled()?;
            let path = folder.join(relative);
            fs::create_dir_all(path.parent().unwrap())?;
            let mut source =
                File::open(&original).with_context(|| original.display().to_string())?;
            let permissions = source.metadata()?.permissions();
            let mut copy = File::create_new(&path)?;
            let options = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .unix_permissions(permissions.mode());
            archive.start_file(relative, options)?;
            loop {
                check_cancelled()?;
                let count = source.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                copy.write_all(&buffer[..count])?;
                archive.write_all(&buffer[..count])?;
            }
            copy.set_permissions(permissions)?;
        }
        let archive = archive.finish()?;
        check_cancelled()?;
        archive.persist_noclobber(&zip)?;
        Ok(())
    };
    if let Err(error) = write() {
        fs::remove_dir_all(&folder)?;
        return Err(error);
    }
    Ok(Package { folder, zip })
}
