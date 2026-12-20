//! A Dev package belongs to a particular checkout, its inputs and the exact
//! signed bytes it produced. Only the build and snapshot share the lock.
mod launch;
pub use launch::{LaunchError, Mode, Run};

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, ErrorKind, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use factory_types::{Channel, ChildCommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::{
    Inspection, InspectionFile, check_channel, directory, json, process, regular, verify,
    verify_with,
};

const BUILD: Duration = Duration::from_secs(1800);
const RECEIPT: &str = "self-host.json";

// Include new and uncommitted inputs too. Only generated checkout data is
// ignored. Every entry in the signed app is part of its digest.
fn walk(
    root: &Path,
    relative: &Path,
    sources: bool,
    inspection: Inspection<'_>,
    visit: &mut impl FnMut(&Path, &fs::Metadata) -> Result<()>,
) -> Result<()> {
    inspection.check()?;
    let path = root.join(relative);
    let info = path
        .symlink_metadata()
        .with_context(|| path.display().to_string())?;
    ensure!(
        info.is_dir() || info.is_file() && (sources || info.nlink() == 1),
        "unexpected link or special file at {}",
        path.display()
    );
    visit(relative, &info)?;
    if info.is_dir() {
        let mut names = fs::read_dir(path)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        names.sort_unstable();
        for name in names {
            let child = relative.join(&name);
            if sources
                && (name == ".DS_Store"
                    || name == "__pycache__"
                    || matches!(
                        child.to_str(),
                        Some(
                            "examples/native-module/target"
                                | "examples/native-module/.pnpm"
                                | "examples/native-module/.cargo"
                        )
                    ))
            {
                continue;
            }
            walk(root, &child, sources, inspection, visit)?;
        }
    }
    Ok(())
}

fn digest(
    root: &Path,
    inputs: &[&str],
    sources: bool,
    inspection: Inspection<'_>,
) -> Result<String> {
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    for input in inputs {
        walk(
            root,
            Path::new(input),
            sources,
            inspection,
            &mut |relative, info| {
                digest.update(relative.as_os_str().as_encoded_bytes());
                digest.update([0, u8::from(info.is_dir())]);
                if info.is_file() {
                    digest.update((info.mode() & 0o111).to_le_bytes());
                    let mut file = InspectionFile::open(&root.join(relative), inspection)?;
                    let mut hash = Sha256::new();
                    loop {
                        let count = file.read(&mut buffer)?;
                        if count == 0 {
                            break;
                        }
                        hash.update(&buffer[..count]);
                    }
                    digest.update(hash.finalize());
                }
                Ok(())
            },
        )?;
    }
    Ok(hex::encode(digest.finalize()))
}

pub fn inputs(root: &Path) -> Result<String> {
    directory(&root.join(".cargo"))?;
    digest(
        root,
        &[
            "build-channel",
            "channels.json",
            "nsh.json",
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".cargo/config.toml",
            "package.json",
            "pnpm-lock.yaml",
            "pnpm-workspace.yaml",
            "crates",
            "assets",
            "man",
            "protocol",
            "scripts",
            "examples",
        ],
        true,
        Inspection::default(),
    )
}

fn bundle_digest(bundle: &Path, inspection: Inspection<'_>) -> Result<String> {
    directory(bundle)?;
    digest(bundle, &[""], false, inspection)
}

fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Receipt {
    checkout: PathBuf,
    sources: String,
    bundle: String,
}

struct Build {
    root: PathBuf,
    output: PathBuf,
    bundle: PathBuf,
    // Only the publisher owns this lock. Xcode can leave a service running
    // long after the compiler exits, so never inherit it into a tool.
    _lock: File,
}

impl Build {
    fn lock(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        check_channel(&root, "dev", Inspection::default())?;
        let output = root.join(".nsh/out");
        for dir in [root.join(".nsh"), output.clone()] {
            if let Err(e) = fs::create_dir(&dir)
                && e.kind() != ErrorKind::AlreadyExists
            {
                return Err(e.into());
            }
            directory(&dir)?;
        }
        let path = output.join(".self-host-build.lock");
        let lock = OpenOptions::new()
            .append(true)
            .create(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        regular(&path)?;
        let wait = Inspection {
            deadline: Instant::now() + BUILD,
            cancelled: &process::cancelled,
        };
        loop {
            wait.check().context("waiting for the Dev build lock")?;
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    #[allow(
                        clippy::disallowed_methods,
                        reason = "file locks do not offer a timed wait"
                    )]
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        let bundle = output.join(format!("{}.app", Channel::Dev.name()));
        Ok(Self {
            root,
            output,
            bundle,
            _lock: lock,
        })
    }

    fn inspect(&self, bundle: &Path) -> Result<Receipt> {
        verify(&self.root, "dev", bundle)?;
        Ok(Receipt {
            checkout: self.root.clone(),
            bundle: bundle_digest(bundle, Inspection::default())?,
            sources: inputs(&self.root)?,
        })
    }

    fn record(&self, expected: &str) -> Result<()> {
        let receipt = self.inspect(&self.bundle)?;
        ensure!(
            receipt.sources == expected,
            "sources changed during packaging, rebuild before launching"
        );
        let mut temp = NamedTempFile::new_in(&self.output)?;
        serde_json::to_writer(temp.as_file_mut(), &receipt)?;
        temp.as_file().sync_all()?;
        ensure!(!process::cancelled(), "cancelled");
        temp.persist(self.output.join(RECEIPT))?;
        Ok(())
    }

    fn package(&self, args: &[&str], self_host: bool) -> Result<()> {
        // Never let an interrupted build leave a receipt authorizing old bytes.
        let path = self.output.join(RECEIPT);
        if exists(&path)? {
            regular(&path)?;
            fs::remove_file(path)?;
        }
        let before = inputs(&self.root)?;
        let scratch = tempfile::Builder::new()
            .prefix(".package-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&self.output)?;
        let mut command = ChildCommand::new("bash")
            .current_dir(&self.root)
            .arg("scripts/build-dev-bundle.sh")
            .arg(scratch.path())
            .args(args.iter().copied());
        if self_host {
            command = command.env("BRUK_DEV_SIGN_IDENTITY", "-");
        }
        process::build(command, BUILD, self_host)?;
        let staged = scratch.path().join(self.bundle.file_name().unwrap());
        verify(&self.root, "dev", &staged)?;
        ensure!(
            before == inputs(&self.root)?,
            "sources changed during packaging"
        );
        let previous = scratch.path().join("previous.app");
        if exists(&self.bundle)? {
            self.check_previous().with_context(|| {
                format!(
                    "move the unrelated bundle at {} before rebuilding",
                    self.bundle.display()
                )
            })?;
            fs::rename(&self.bundle, &previous)?;
        }
        if let Err(error) = fs::rename(&staged, &self.bundle) {
            if exists(&previous)? {
                fs::rename(previous, &self.bundle)?;
            }
            return Err(error.into());
        }
        self.record(&before)
    }

    fn check_previous(&self) -> Result<()> {
        directory(&self.bundle)?;
        directory(&self.bundle.join("Contents"))?;
        let plist = self.bundle.join("Contents/Info.plist");
        regular(&plist)?;
        let output = Inspection::default().run(
            ChildCommand::new("/usr/bin/plutil")
                .args(["-extract", "CFBundleIdentifier", "raw"])
                .arg(plist),
        )?;
        ensure!(
            output.success() && output.stdout_text().trim_end() == Channel::Dev.identifier(),
            "unexpected bundle identifier"
        );
        Ok(())
    }
}

pub fn write_receipt(root: &Path, expected: &str) -> Result<()> {
    Build::lock(root)?.record(expected)
}

pub fn valid_package_args(args: &[&str]) -> bool {
    args.iter().all(|arg| {
        matches!(
            *arg,
            "-v" | "--verbose" | "--arch" | "arm64" | "x86_64" | "universal"
        ) || arg.starts_with("--arch=")
    })
}

pub fn package(root: &Path, args: &[&str]) -> Result<()> {
    ensure!(valid_package_args(args), "unexpected package option");
    Build::lock(root)?.package(args, false)
}

/// The expected digest stays with the caller, outside the mutable app bundle.
pub struct Snapshot {
    checkout: PathBuf,
    bundle: PathBuf,
    digest: String,
}

/// The public self-host command only runs built-in scenarios. Port and
/// credential selection belongs to the individual loopback checks.
pub enum Check {
    Workflow { modules: bool, trace_links: bool },
    Feature,
    Artifacts,
    Telemetry,
}

/// Return the final report only when every requested check has passed and
/// the desktop and private copy have been cleaned up.
pub fn exercise(root: &Path, check: Check, rebuild: bool, timeout: Duration) -> Result<Value> {
    ensure!(
        !timeout.is_zero() && Instant::now().checked_add(timeout).is_some(),
        "invalid timeout"
    );
    let temp = tempfile::Builder::new()
        .prefix("bruk-self-host-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|_| LaunchError::Home)?;
    let bundle = temp.path().join(format!("{}.app", Channel::Dev.name()));
    let private = snapshot(root, &bundle, rebuild).map_err(|_| {
        if process::cancelled() {
            anyhow::anyhow!(LaunchError::Cancelled)
        } else if rebuild {
            anyhow::anyhow!("Dev bundle preparation failed, run pnpm package for build diagnostics")
        } else {
            anyhow::anyhow!(
                "Dev bundle preparation failed, check for stale inputs or run pnpm package for build diagnostics"
            )
        }
    })?;
    let result = match check {
        Check::Telemetry => crate::telemetry::exercise(&private, timeout)?,
        Check::Workflow {
            modules,
            trace_links,
        } => private.report(
            Mode::Run {
                modules,
                trace_links,
            },
            timeout,
        )?,
        Check::Feature => private.report(Mode::Feature, timeout)?,
        Check::Artifacts => private.report(Mode::Artifacts, timeout)?,
    };
    temp.close()
        .map_err(|_| anyhow::anyhow!("could not remove private Dev copy"))?;
    ensure!(!process::cancelled(), "self-host cancelled");
    Ok(result)
}

impl Snapshot {
    fn report(&self, mode: Mode<'_>, timeout: Duration) -> Result<Value> {
        let run = self.launch(mode, timeout)?;
        let mut result =
            json!({"channel":"dev","profile":run.profile,"pid":run.pid,"result":"succeeded"});
        match mode {
            Mode::Run {
                modules,
                trace_links,
            } => {
                if trace_links {
                    result["trace_links"] = json!("passed");
                }
                if modules {
                    result["module_checks"] = json!("passed");
                }
            }
            Mode::Artifacts => result["artifacts"] = json!("passed"),
            Mode::Feature => result["feature"] = json!("passed"),
            _ => unreachable!("loopback scenarios have separate reports"),
        }
        Ok(result)
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// Call for every launch, including repeated launches from one snapshot.
    pub fn checked_executable(&self) -> Result<PathBuf> {
        check_copy(&self.checkout, &self.bundle, &self.digest)
    }
}

pub fn check_copy(root: &Path, bundle: &Path, expected: &str) -> Result<PathBuf> {
    check_copy_with(root, bundle, expected, Inspection::default())
}

fn check_copy_with(
    root: &Path,
    bundle: &Path,
    expected: &str,
    inspection: Inspection<'_>,
) -> Result<PathBuf> {
    let image = verify_with(root, "dev", bundle, inspection)?;
    ensure!(
        bundle_digest(bundle, inspection)? == expected,
        "Dev bundle changed while preparing the launch"
    );
    Ok(image)
}

fn snapshot_path(bundle: &Path, destination: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(destination)?;
    let parent = path
        .parent()
        .context("missing snapshot parent")?
        .canonicalize()?;
    // Creating a child of the signed bundle would make the copy walk into
    // itself. Compare directory identity even on case-insensitive volumes.
    let source = bundle.metadata()?;
    for ancestor in parent.ancestors() {
        let dir = ancestor.metadata()?;
        ensure!(
            (dir.dev(), dir.ino()) != (source.dev(), source.ino()),
            "snapshot destination is inside the Dev bundle"
        );
    }
    Ok(parent.join(path.file_name().context("missing snapshot name")?))
}

pub fn snapshot(root: &Path, destination: &Path, rebuild: bool) -> Result<Snapshot> {
    let build = Build::lock(root)?;
    let receipt = build.output.join(RECEIPT);
    if rebuild || (!exists(&build.bundle)? && !exists(&receipt)?) {
        build.package(&[], true)?;
    }
    let expected: Receipt = json(&receipt, Inspection::default())
        .context("missing build receipt or invalid content, run pnpm package")?;
    ensure!(
        expected == build.inspect(&build.bundle)?,
        "stale or foreign Dev bundle, run pnpm package"
    );

    let destination = snapshot_path(&build.bundle, destination)?;
    walk(
        &build.bundle,
        Path::new(""),
        false,
        Inspection::default(),
        &mut |relative, info| {
            let target = destination.join(relative);
            if relative.as_os_str().is_empty() {
                fs::DirBuilder::new().mode(0o700).create(target)?;
            } else if info.is_dir() {
                fs::create_dir(target)?;
            } else {
                fs::copy(build.bundle.join(relative), target)?;
            }
            Ok(())
        },
    )?;
    let snapshot = Snapshot {
        checkout: build.root.clone(),
        bundle: destination,
        digest: expected.bundle,
    };
    snapshot.checked_executable()?;
    Ok(snapshot)
}
