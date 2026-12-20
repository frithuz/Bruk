//! Package the public SDK examples without adding build tools to their workspace.
use std::{
    fs::{self, File},
    io::{self, ErrorKind},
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
fn build(workspace: &Path, example: &str) -> Result<PathBuf> {
    let output = ChildCommand::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args([
            "build",
            "--locked",
            "--offline",
            "--example",
            example,
            "--message-format=json-render-diagnostics",
        ])
        .current_dir(workspace)
        .timeout(Duration::from_secs(300))
        .run_cancellable(&crate::interrupt::cancelled)?;
    ensure!(
        output.success() && !output.output_incomplete,
        "could not build {example} ({}): {}",
        output.status,
        output.stderr_text()
    );
    for line in output
        .stdout
        .split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
    {
        let event: Value = serde_json::from_slice(line).context("invalid Cargo message")?;
        if event["reason"] == "compiler-artifact"
            && event["target"]["name"] == example
            && event["target"]["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "example"))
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
    bail!("Cargo did not report the {example} example executable")
}

/// Produce both installable variants, preserving the files and Unix modes in
/// each. Reserve the directory exclusively and publish the ZIP without replacing
/// any pre-existing output, including dangling links.
pub fn package_example(example: &str, parent: &Path) -> Result<Package> {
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

    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/native-module");
    let source = workspace.join(example);
    let binary = build(&workspace, example)?;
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
        for (relative, original) in files {
            let path = folder.join(relative);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::copy(&original, &path).with_context(|| original.display().to_string())?;
            let mut copy = File::open(&path)?;
            let options = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .unix_permissions(copy.metadata()?.permissions().mode());
            archive.start_file(relative, options)?;
            io::copy(&mut copy, &mut archive)?;
        }
        archive.finish()?.persist_noclobber(&zip)?;
        Ok(())
    };
    if let Err(error) = write() {
        fs::remove_dir_all(&folder)?;
        return Err(error);
    }
    Ok(Package { folder, zip })
}
