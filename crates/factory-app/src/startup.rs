//! The two desktop entry points share argument handling and a single handoff to the UI thread.
use std::{ffi::OsString, path::Path, process, sync::Mutex};

use factory_config::profile::Launch;
use factory_types::Channel;

static PENDING: Mutex<Option<Launch>> = Mutex::new(None);

pub fn helpers(version: fn() -> String) {
    if let Some(code) = factory_verify::run_if_asked()
        .or_else(|| factory_mcp::run_if_asked(version))
        .or_else(factory_licenses::run_if_asked)
        .or_else(factory_modules::McpRelay::run_if_asked)
    {
        process::exit(code);
    }
    #[cfg(target_os = "macos")]
    if let Some(code) = crate::upgrade::run_if_asked() {
        process::exit(code);
    }
}

/// The profile that `args` open the app with, or why they don't open it.
pub(crate) fn profile_name(args: &[OsString], channel: Channel) -> Result<Option<&str>, String> {
    const USAGE: &str = "Use --dev-profile <name> once, with a single profile name.";
    let mut name = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--dev-profile") if name.is_none() => {
                if channel != Channel::Dev {
                    return Err("Only Bruk Dev accepts --dev-profile.".into());
                }
                let value = args.next().and_then(|s| s.to_str()).ok_or(USAGE)?;
                if value.trim().is_empty() || value.starts_with('-') {
                    return Err(USAGE.into());
                }
                name = Some(value);
            }
            Some("--fps") => {}
            Some(arg) if arg.starts_with("-psn_") => {}
            // Finder supplies these launch defaults in pairs.
            Some(
                "-NSDocumentRevisionsDebugMode"
                | "-ApplePersistenceIgnoreState"
                | "-AppleLanguages"
                | "-AppleLocale",
            ) => {
                args.next()
                    .and_then(|s| s.to_str())
                    .filter(|value| !value.starts_with('-'))
                    .ok_or(USAGE)?;
            }
            _ => return Err(USAGE.into()),
        }
    }
    Ok(name)
}

fn inside_bundle(exe: &Path) -> bool {
    exe.parent()
        .is_some_and(|dir| dir.ends_with("Contents/MacOS"))
}

/// Native Shell also builds a program that calls the registry solely to describe the
/// components. Defer unbundled startup to App so that describing a build opens no profile.
pub(crate) fn native() {
    helpers(factory_updater::current_version);
    if std::env::current_exe().is_ok_and(|exe| inside_bundle(&exe)) {
        prepare();
    }
}

fn resolve() -> Result<Launch, String> {
    let channel = Channel::current();
    // Keep this identity in the final, stripped executable for offline signature checks.
    std::hint::black_box(Channel::embedded_marker());
    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    if inside_bundle(&exe) {
        factory_updater::validate_identity(&exe, channel)?;
        #[cfg(unix)]
        if std::env::var_os("NSH_APP_DIR").is_some() {
            // A workflow in a Native Shell development host may inherit its
            // resources override. Restart this same image with its own resources
            // before the host reads app.json, without mutating a shared environment.
            use std::os::unix::process::CommandExt;
            let err = process::Command::new(&exe)
                .args(std::env::args_os().skip(1))
                .env_remove("NSH_APP_DIR")
                .exec();
            return Err(format!(
                "Cannot launch with this bundle's resources ({err})."
            ));
        }
    } else if channel == Channel::Release {
        return Err("Open the signed Bruk.app bundle to use Release data.".into());
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(bruk_dev)]
    if let [mode, token, options @ ..] = args.as_slice()
        && mode == "--self-host"
        && (options.is_empty()
            || matches!(options, [flag] if matches!(flag.to_str(),
                Some("--workflow-events" | "--document-events" | "--artifacts" | "--feature" | "--archive" |
                     "--trace-links" | "--telemetry" | "--telemetry-viewer"))))
    {
        crate::self_host::run(token, options.first().map(|flag| flag.as_os_str()));
    }
    let name = profile_name(&args, channel)?;
    let launch = Launch::system(channel, name).map_err(|err| err.to_string())?;
    if channel == Channel::Dev {
        crate::sessions::sweep(&launch);
    }
    Ok(launch)
}

fn resolve_or_exit() -> Launch {
    resolve().unwrap_or_else(|error| {
        let title = format!("{} could not start", Channel::current().name());
        eprintln!("{title}. {error}");
        // Launch Services has no terminal in which to show a folder conflict.
        // Pass the message as data, including any quotes in a custom folder path.
        #[cfg(target_os = "macos")]
        if std::env::var("XPC_SERVICE_NAME").is_ok_and(|name| name.starts_with("application."))
            && std::env::current_exe().is_ok_and(|exe| inside_bundle(&exe))
        {
            let _ = process::Command::new("/usr/bin/osascript")
                .args([
                    "-e",
                    "on run argv",
                    "-e",
                    "display alert (item 1 of argv) message (item 2 of argv) as critical",
                    "-e",
                    "end run",
                    "--",
                    &title,
                    &error,
                ])
                .status();
        }
        process::exit(1)
    })
}

pub(crate) fn stage(launch: Launch) {
    *PENDING.lock().unwrap() = Some(launch);
}

/// Called before Native Shell reads any saved window state.
pub fn prepare() -> Option<std::path::PathBuf> {
    let launch = resolve_or_exit();
    let dir = launch
        .profile()
        .filter(|p| p.channel() == Channel::Dev)
        .map(|p| p.home().root().join(".nsh"));
    stage(launch);
    dir
}

thread_local! {
    static INJECTED: std::cell::RefCell<Option<Launch>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn inject(launch: Launch) {
    INJECTED.set(Some(launch));
}

pub(crate) fn take_launch() -> Launch {
    if let Some(launch) = INJECTED.take() {
        return launch;
    }
    let launch = PENDING.lock().unwrap().take();
    launch.unwrap_or_else(resolve_or_exit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_explicit_single_dev_profile_persists() {
        let args = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(profile_name(&[], Channel::Dev).unwrap(), None);
        let named = args(&["--dev-profile", "UI Testing"]);
        assert_eq!(
            profile_name(&named, Channel::Dev).unwrap(),
            Some("UI Testing")
        );
        assert!(profile_name(&named, Channel::Release).is_err());
        for bad in [
            &["--dev-profile"][..],
            &["--dev-profile", " "],
            &["--dev-profile", "--dev-profile"],
            &["--dev-profile", "a", "--dev-profile", "b"],
            &["--dev-profile", "a", "mcp"],
            &["--dev-profile", "a", "--self-host", "id"],
            &["-AppleLocale", "--dev-profile"],
            &["--dev-profile=a"],
            &["--release"],
        ] {
            assert!(profile_name(&args(bad), Channel::Dev).is_err(), "{bad:?}");
        }
    }
}
