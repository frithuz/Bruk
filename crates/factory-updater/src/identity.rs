//! Compare packaging metadata with the compiled identity. Nothing here chooses a channel.

use std::{
    fs,
    io::BufRead as _,
    path::{Path, PathBuf},
    process::Command,
};

use factory_types::Channel;
use serde_json::Value;

/// A packaged desktop must match both Native Shell and macOS before opening a profile.
/// The bundle's *filename* can change without changing its identity.
pub fn validate_identity(exe: &Path, channel: Channel) -> Result<(), String> {
    let contents = exe
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| "Cannot find the application's Contents folder.".to_owned())?;
    let packaged = bundle_executable(contents, channel)?;
    if exe != packaged {
        return Err("The running executable does not match Info.plist.".to_owned());
    }
    Ok(())
}

fn bundle_executable(contents: &Path, channel: Channel) -> Result<PathBuf, String> {
    let plist = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(contents.join("Info.plist"))
        .output()
        .map_err(|err| format!("Cannot read the application identity: {err}"))?;
    let info: Value = serde_json::from_slice(&plist.stdout)
        .map_err(|_| "Missing or invalid Info.plist.".to_owned())?;
    let app: Value = serde_json::from_slice(
        &fs::read(contents.join("Resources/nsh/app.json"))
            .map_err(|err| format!("Cannot read Native Shell app.json: {err}"))?,
    )
    .map_err(|_| "Invalid Native Shell app.json.".to_owned())?;
    if !plist.status.success()
        || info["CFBundleIdentifier"] != channel.identifier()
        || info["CFBundleName"] != channel.name()
        || info["CFBundleDisplayName"] != channel.name()
        || app["id"] != channel.identifier()
        || app["name"] != channel.name()
        || app.get("dataDir").is_some()
        || app.get("logDir").is_some()
        || app["window"]["restoreBounds"] != (channel == Channel::Release)
        || !app["version"].is_string()
        || app["version"] != info["CFBundleShortVersionString"]
    {
        return Err(format!(
            "The application metadata does not match {}. Rebuild or reinstall this app.",
            channel.name()
        ));
    }
    let name = info["CFBundleExecutable"]
        .as_str()
        .filter(|s| !matches!(*s, "" | "." | "..") && !s.contains('/'))
        .ok_or_else(|| "Missing or invalid CFBundleExecutable.".to_owned())?;
    let exe = contents.join("MacOS").join(name);
    if !exe.is_file() || exe.is_symlink() {
        return Err("The app's executable is missing or linked.".to_owned());
    }
    Ok(exe)
}

/// The archive came from the same signing team. Also require a Release executable, even if
/// somebody packed a Dev build in an otherwise intact Release bundle. Never run the candidate.
pub(super) fn validate_candidate(bundle: &Path) -> Result<(), String> {
    let exe = bundle_executable(&bundle.join("Contents"), Channel::Release)?;
    let file =
        fs::File::open(exe).map_err(|err| format!("Cannot read the new executable: {err}"))?;
    let mut image = std::io::BufReader::new(file);
    let mut part = Vec::new();
    let mut release = false;
    // Keep the candidate's literal marker out of a Dev binary. A linked image must only
    // contain the marker emitted by its own factory-types build.
    while image
        .read_until(b'!', &mut part)
        .map_err(|err| err.to_string())?
        != 0
    {
        if let Some(prefix) = part.strip_suffix(b"release!") {
            release |= prefix.ends_with(b"BRUK-CHANNEL:");
        } else if let Some(prefix) = part.strip_suffix(b"dev!")
            && prefix.ends_with(b"BRUK-CHANNEL:")
        {
            return Err("Cannot install Bruk Dev as a Release update.".to_owned());
        }
        part.clear();
    }
    if !release {
        return Err("The update has no embedded Release identity.".to_owned());
    }
    Ok(())
}
