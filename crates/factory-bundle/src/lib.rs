//! Development checks for the checkout's executable and macOS app bundle.
//! Static inspection must never launch the app, even when checking its signature.

pub mod process;
pub mod self_host;
pub mod telemetry;

use std::{
    fs::{File, OpenOptions},
    io::{self, BufReader, ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use aho_corasick::AhoCorasick;
use anyhow::{Context, Result, bail, ensure};
use factory_types::{ChildCommand, ChildOutput};
use rustix::fs::{Access, access};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Share one budget across the static inspection and its subprocesses.
#[derive(Clone, Copy)]
struct Inspection<'a> {
    deadline: Instant,
    cancelled: &'a dyn Fn() -> bool,
}

impl Default for Inspection<'_> {
    fn default() -> Self {
        Self {
            deadline: Instant::now() + Duration::from_secs(90),
            cancelled: &process::cancelled,
        }
    }
}

impl Inspection<'_> {
    fn check(self) -> io::Result<()> {
        if (self.cancelled)() {
            // Interrupted is retried automatically by many readers.
            return Err(io::Error::other("cancelled"));
        }
        if Instant::now() >= self.deadline {
            return Err(io::Error::new(ErrorKind::TimedOut, "operation timed out"));
        }
        Ok(())
    }

    fn run(self, command: ChildCommand) -> Result<ChildOutput> {
        self.check()?;
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        process::run(
            command,
            remaining.min(Duration::from_secs(30)),
            self.cancelled,
        )
    }
}

struct InspectionFile<'a> {
    file: File,
    inspection: Inspection<'a>,
}

impl<'a> InspectionFile<'a> {
    fn open(path: &Path, inspection: Inspection<'a>) -> Result<Self> {
        inspection.check()?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        ensure!(
            file.metadata()?.is_file(),
            "invalid file at {}",
            path.display()
        );
        Ok(Self { file, inspection })
    }
}

impl Read for InspectionFile<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.inspection.check()?;
        self.file.read(buffer)
    }
}

fn regular(path: &Path) -> Result<()> {
    let metadata = path
        .symlink_metadata()
        .with_context(|| path.display().to_string())?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "expected a regular file with a single link at {}",
        path.display()
    );
    Ok(())
}

fn directory(path: &Path) -> Result<()> {
    // A trailing separator otherwise makes lstat follow a link to a directory.
    let path = path.components().collect::<PathBuf>();
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "expected directory at {}",
        path.display()
    );
    Ok(())
}

fn json<T: DeserializeOwned>(path: &Path, inspection: Inspection<'_>) -> Result<T> {
    regular(path)?;
    let input = InspectionFile::open(path, inspection)?;
    serde_json::from_reader(BufReader::new(input)).with_context(|| path.display().to_string())
}

pub fn check_executable(path: &Path) -> Result<()> {
    // Cargo may hard-link a bare development executable to its copy in target/debug/deps.
    ensure!(
        path.symlink_metadata()?.is_file(),
        "invalid executable at {}",
        path.display()
    );
    access(path, Access::EXEC_OK)?;
    Ok(())
}

/// Scan the entire image, including markers split between reads or in another slice.
pub fn verify_image(channel: &str, image: &Path) -> Result<()> {
    scan_image(channel, image, Inspection::default())
}

fn scan_image(channel: &str, image: &Path, inspection: Inspection<'_>) -> Result<()> {
    check_executable(image)?;
    let expected = match channel {
        "dev" => 0,
        "release" => 1,
        _ => bail!("unknown build channel {channel}"),
    };
    let markers = AhoCorasick::new(["BRUK-CHANNEL:dev!", "BRUK-CHANNEL:release!"])?;
    let mut found = false;
    let input = InspectionFile::open(image, inspection)?;
    for marker in markers.stream_find_iter(input) {
        ensure!(
            marker?.pattern().as_usize() == expected,
            "unexpected embedded identity (expected {channel})"
        );
        found = true;
    }
    ensure!(found, "missing embedded {channel} identity");
    Ok(())
}

fn inspect(bundle: &Path, inspection: Inspection<'_>) -> Result<(PathBuf, Value)> {
    directory(bundle)?;
    let contents = bundle.join("Contents");
    directory(&contents)?;
    let plist = contents.join("Info.plist");
    regular(&plist)?;
    // Apple's reader accepts binary as well as XML plists.
    let output = inspection.run(
        ChildCommand::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-", "--"])
            .arg(&plist),
    )?;
    ensure!(
        output.status.success(),
        "invalid Info.plist at {}",
        plist.display()
    );
    let info: Value = serde_json::from_slice(&output.stdout)?;
    let name = info["CFBundleExecutable"]
        .as_str()
        .context("missing CFBundleExecutable")?;
    ensure!(
        !matches!(name, "" | "." | "..") && !name.contains('/') && !name.contains(char::is_control),
        "invalid CFBundleExecutable"
    );
    let macos = contents.join("MacOS");
    let image = macos.join(name);
    directory(&macos)
        .and_then(|_| regular(&image))
        .and_then(|_| check_executable(&image))
        .with_context(|| format!("no executable at {}", image.display()))?;
    Ok((image, info))
}

/// Locate an executable without following links through the bundle.
pub fn executable(bundle: &Path) -> Result<PathBuf> {
    Ok(inspect(&std::path::absolute(bundle)?, Inspection::default())?.0)
}

fn check_resources(
    resources: &Path,
    info: &Value,
    config: &Value,
    inspection: Inspection<'_>,
) -> Result<()> {
    directory(resources)?;
    for (property, key) in [
        ("CFBundleIdentifier", "id"),
        ("CFBundleName", "name"),
        ("CFBundleDisplayName", "name"),
        ("CFBundleShortVersionString", "version"),
    ] {
        ensure!(
            info[property] == config[key],
            "unexpected or missing {property}"
        );
    }
    let build = config["build"]
        .as_u64()
        .context("missing build number")?
        .to_string();
    ensure!(
        info["CFBundleVersion"] == build,
        "unexpected CFBundleVersion"
    );
    ensure!(
        info["CFBundleIconFile"] == "AppIcon",
        "unexpected CFBundleIconFile"
    );
    regular(&resources.join("AppIcon.icns"))?;
    if let Some(icon) = info.get("CFBundleIconName") {
        let name = config["name"].as_str().context("missing app name")?;
        ensure!(
            *icon == name.replace(' ', ""),
            "unexpected CFBundleIconName"
        );
        regular(&resources.join("Assets.car"))?;
    }
    let nsh = resources.join("nsh");
    directory(&nsh)?;
    let app: Value = json(&nsh.join("app.json"), inspection)?;
    for key in ["name", "id", "version"] {
        ensure!(app[key] == config[key], "unexpected packaged {key}");
    }
    ensure!(
        app.get("dataDir").is_none() && app.get("logDir").is_none(),
        "packaged storage override"
    );
    ensure!(app.get("updater").is_none(), "unexpected inline updater");
    ensure!(
        app["window"]["restoreBounds"] == config["window"]["restoreBounds"],
        "unexpected window restoration policy"
    );
    let assets = nsh.join("assets");
    match assets.symlink_metadata() {
        Ok(metadata) => ensure!(metadata.is_dir(), "invalid packaged assets"),
        Err(error) if error.kind() == ErrorKind::NotFound && config.get("updater").is_none() => {
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    }
    let updater = assets.join("nsh-updater.json");
    if let Some(updater_config) = config.get("updater") {
        let shipped: Value = json(&updater, inspection)?;
        // Only the stamped GitHub feed is part of Bruk's policy. A second source
        // can invalidate the updater or redirect updates to an unrelated feed.
        let mut expected = serde_json::json!({
            "github": updater_config["github"],
            "publicKey": updater_config["publicKey"],
        });
        ensure!(
            &expected == updater_config,
            "unexpected updater configuration"
        );
        for key in ["id", "name", "version", "build"] {
            expected[key] = config[key].clone();
        }
        ensure!(shipped == expected, "unexpected packaged updater settings");
    } else {
        ensure!(
            matches!(updater.symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound),
            "unexpected Dev updater"
        );
    }
    Ok(())
}

fn check_channel(root: &Path, channel: &str, inspection: Inspection<'_>) -> Result<()> {
    let output = inspection.run(ChildCommand::new("bash").current_dir(root).args([
        "scripts/channel.sh",
        "validate",
        channel,
    ]))?;
    ensure!(
        output.success(),
        "invalid {channel} configuration: {}",
        output.stderr_text()
    );
    Ok(())
}

fn checked_identity(
    root: &Path,
    channel: &str,
    bundle: &Path,
    inspection: Inspection<'_>,
) -> Result<(PathBuf, String)> {
    check_channel(root, channel, inspection)?;
    let config: Value = json(&root.join("nsh.json"), inspection)?;
    let (image, info) = inspect(bundle, inspection)?;
    check_resources(
        &bundle.join("Contents/Resources"),
        &info,
        &config,
        inspection,
    )?;
    scan_image(channel, &image, inspection)?;
    let contents = bundle.join("Contents");
    let helpers = contents.join("Helpers");
    let fixture = contents.join(factory_types::self_host::MODULE_FIXTURE);
    match helpers.symlink_metadata() {
        Ok(metadata) => ensure!(metadata.is_dir(), "invalid bundled Helpers directory"),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    match fixture.symlink_metadata() {
        Ok(_) => {
            ensure!(channel == "dev", "unexpected Dev fixture in Release");
            regular(&fixture)?;
            check_executable(&fixture)?;
        }
        // An unsigned staging bundle has no fixture yet.
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok((
        image,
        config["id"].as_str().context("missing identifier")?.into(),
    ))
}

/// Before stripping or signing, all checks except codesign must already pass.
pub fn verify_unsigned(root: &Path, channel: &str, bundle: &Path) -> Result<PathBuf> {
    Ok(checked_identity(
        root,
        channel,
        &std::path::absolute(bundle)?,
        Inspection::default(),
    )?
    .0)
}

/// Validate the complete signed bundle and return its absolute executable path.
pub fn verify(root: &Path, channel: &str, bundle: &Path) -> Result<PathBuf> {
    verify_with(root, channel, bundle, Inspection::default())
}

fn verify_with(
    root: &Path,
    channel: &str,
    bundle: &Path,
    inspection: Inspection<'_>,
) -> Result<PathBuf> {
    let bundle = std::path::absolute(bundle)?;
    let (image, id) = checked_identity(root, channel, &bundle, inspection)?;
    let signature = inspection.run(
        ChildCommand::new("codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&bundle),
    )?;
    ensure!(
        signature.status.success(),
        "invalid code signature: {}",
        String::from_utf8_lossy(&signature.stderr)
    );
    let check_identifier = |path: &Path, expected: String| -> Result<()> {
        let display = inspection.run(
            ChildCommand::new("codesign")
                .args(["--display", "--verbose=2"])
                .arg(path),
        )?;
        ensure!(
            display.status.success() && display.stderr_text().lines().any(|line| line == expected),
            "unexpected signing identifier"
        );
        Ok(())
    };
    check_identifier(&bundle, format!("Identifier={id}"))?;
    if channel == "dev" {
        let fixture = bundle
            .join("Contents")
            .join(factory_types::self_host::MODULE_FIXTURE);
        regular(&fixture)?;
        check_identifier(&fixture, format!("Identifier={id}.fixture"))?;
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspection_checks_callback_cancellation_on_every_read() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(temp.path(), b"{}").unwrap();
        let stop = std::cell::Cell::new(false);
        let cancelled = || stop.get();
        let inspection = Inspection {
            cancelled: &cancelled,
            ..Inspection::default()
        };
        let mut input = InspectionFile::open(temp.path(), inspection).unwrap();
        let mut byte = [0];
        input.read_exact(&mut byte).unwrap();
        stop.set(true);
        assert_eq!(input.read(&mut byte).unwrap_err().to_string(), "cancelled");
    }

    #[test]
    fn inspection_checks_the_deadline_on_every_read() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(temp.path(), b"{}").unwrap();
        let mut input = InspectionFile::open(temp.path(), Inspection::default()).unwrap();
        let mut byte = [0];
        input.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [b'{']);
        input.inspection.deadline = Instant::now();
        assert_eq!(
            input.read(&mut byte).unwrap_err().kind(),
            ErrorKind::TimedOut
        );
    }
}
