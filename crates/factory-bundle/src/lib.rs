//! Development checks for the checkout's executable and macOS app bundle.
//! Static inspection must never launch the app, even when checking its signature.

use std::{
    fs::File,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

use aho_corasick::AhoCorasick;
use anyhow::{Context, Result, bail, ensure};
use rustix::fs::{Access, access};
use serde_json::Value;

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

fn json(path: &Path) -> Result<Value> {
    regular(path)?;
    serde_json::from_reader(File::open(path)?).with_context(|| path.display().to_string())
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
    check_executable(image)?;
    let expected = match channel {
        "dev" => 0,
        "release" => 1,
        _ => bail!("unknown build channel {channel}"),
    };
    let markers = AhoCorasick::new(["BRUK-CHANNEL:dev!", "BRUK-CHANNEL:release!"])?;
    let mut found = false;
    for marker in markers.stream_find_iter(File::open(image)?) {
        ensure!(
            marker?.pattern().as_usize() == expected,
            "unexpected embedded identity (expected {channel})"
        );
        found = true;
    }
    ensure!(found, "missing embedded {channel} identity");
    Ok(())
}

fn inspect(bundle: &Path) -> Result<(PathBuf, Value)> {
    directory(bundle)?;
    let contents = bundle.join("Contents");
    directory(&contents)?;
    let plist = contents.join("Info.plist");
    regular(&plist)?;
    // Apple's reader accepts binary as well as XML plists.
    let output = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-", "--"])
        .arg(&plist)
        .output()?;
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
    Ok(inspect(&std::path::absolute(bundle)?)?.0)
}

fn check_resources(resources: &Path, info: &Value, config: &Value) -> Result<()> {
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
    let app = json(&nsh.join("app.json"))?;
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
        let shipped = json(&updater)?;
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

fn checked_identity(root: &Path, channel: &str, bundle: &Path) -> Result<(PathBuf, String)> {
    let status = Command::new("bash")
        .current_dir(root)
        .args(["scripts/channel.sh", "validate", channel])
        .status()?;
    ensure!(status.success(), "invalid {channel} configuration");
    let config = json(&root.join("nsh.json"))?;
    let (image, info) = inspect(bundle)?;
    check_resources(&bundle.join("Contents/Resources"), &info, &config)?;
    verify_image(channel, &image)?;
    Ok((
        image,
        config["id"].as_str().context("missing identifier")?.into(),
    ))
}

/// Before stripping or signing, all checks except codesign must already pass.
pub fn verify_unsigned(root: &Path, channel: &str, bundle: &Path) -> Result<PathBuf> {
    Ok(checked_identity(root, channel, &std::path::absolute(bundle)?)?.0)
}

/// Validate the complete signed bundle and return its absolute executable path.
pub fn verify(root: &Path, channel: &str, bundle: &Path) -> Result<PathBuf> {
    let bundle = std::path::absolute(bundle)?;
    let (image, id) = checked_identity(root, channel, &bundle)?;
    let signature = Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&bundle)
        .output()?;
    ensure!(
        signature.status.success(),
        "invalid code signature: {}",
        String::from_utf8_lossy(&signature.stderr)
    );
    let display = Command::new("codesign")
        .args(["--display", "--verbose=2"])
        .arg(&bundle)
        .output()?;
    let expected = format!("Identifier={id}");
    ensure!(
        display.status.success()
            && String::from_utf8_lossy(&display.stderr)
                .lines()
                .any(|line| line == expected),
        "unexpected signing identifier"
    );
    Ok(image)
}
