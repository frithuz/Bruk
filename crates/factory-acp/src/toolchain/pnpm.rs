//! Bruk's own pnpm (the `@pnpm/exe.<platform>` binary from the npm registry), and the settings
//! every pnpm Bruk runs gets, Bruk's or the user's.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use factory_module_api::{
    CancelToken, HostInfo, ModuleContext, ModuleError, ProgressReport, ProgressSink,
    services::{Checksum, DownloadRequest, HttpRequest, ProcessOutput, ProcessSpec},
};
use serde::Deserialize;

use super::{LOG_TARGET, PNPM_MAJOR, node::Phase, version::Version};
use crate::{
    archive::{self, UnpackLimits},
    fsutil::{io_error, make_runnable, parse_timestamp, remove_path, verify_file},
    install::{DOWNLOADS_DIR, InstallError, InstalledVersion, VersionStore},
};

/// The npm registry, for a module's network capability. Bruk downloads its pnpm from it; pnpm
/// itself installs packages from whatever registry `~/.npmrc` names.
pub const NPM_REGISTRY_HOST: &str = "registry.npmjs.org";

/// How long a release has to have been out before Bruk installs it, in minutes: a day.
pub const MINIMUM_RELEASE_AGE_MINUTES: u64 = 1440;

/// The folder in the module's cache folder for pnpm: `home/` (`PNPM_CONFIG_HOME`) and
/// `store/` (`storeDir`).
pub const PNPM_CACHE_DIR: &str = "pnpm";

const NPM_REGISTRY_URL: &str = "https://registry.npmjs.org";
const MAX_PACKUMENT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
const RUN_CHECK_TIMEOUT_SECS: u64 = 120;

/// A pnpm release for this Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PnpmRelease {
    pub(super) version: String,
    /// npm's name for the platform (`"darwin-arm64"`).
    pub(super) platform: &'static str,
    pub(super) tarball: String,
    pub(super) integrity: String,
}

/// npm's name for this Mac's platform, as in `@pnpm/exe.darwin-arm64`.
fn platform(host: &HostInfo) -> Option<&'static str> {
    Some(match (host.os.as_str(), host.arch.as_str()) {
        ("macos", "aarch64") => "darwin-arm64",
        ("linux", "aarch64") => "linux-arm64",
        ("linux", "x86_64") => "linux-x64",
        _ => return None,
    })
}

#[derive(Deserialize)]
struct Packument {
    #[serde(default)]
    versions: BTreeMap<String, PackageVersion>,
    #[serde(default)]
    time: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct PackageVersion {
    dist: Dist,
}

#[derive(Deserialize)]
struct Dist {
    tarball: String,
    #[serde(default)]
    integrity: Option<String>,
}

/// The newest pnpm 12 that has been out for at least a day, as `@pnpm/exe.<platform>`'s
/// tarball and its integrity hash.
pub(super) fn latest_pnpm(
    ctx: &ModuleContext,
    now_unix: u64,
    cancel: &CancelToken,
) -> Result<PnpmRelease, InstallError> {
    let host = ctx.host();
    let platform = platform(host).ok_or_else(|| InstallError::UnsupportedHost {
        os: host.os.clone(),
        arch: host.arch.clone(),
    })?;
    let package = format!("@pnpm/exe.{platform}");
    let packument: Packument = ctx
        .http()
        .get(
            HttpRequest::get(format!("{NPM_REGISTRY_URL}/@pnpm%2Fexe.{platform}"))
                .with_header("Accept", "application/json")
                .with_max_bytes(MAX_PACKUMENT_BYTES)
                .with_timeout_secs(60),
            cancel,
        )
        .and_then(|response| response.error_for_status())
        .and_then(|response| response.json())
        .map_err(|err| InstallError::download(format!("the list of {package} releases"), err))?;
    let cutoff = now_unix.saturating_sub(MINIMUM_RELEASE_AGE_MINUTES * 60);
    let (version, release) = packument
        .versions
        .iter()
        .filter_map(|(version, release)| Some((Version::parse(version)?, version, release)))
        .filter(|(parsed, version, release)| {
            parsed.major == PNPM_MAJOR
                && parsed.is_release()
                && release.dist.integrity.is_some()
                && packument
                    .time
                    .get(*version)
                    .and_then(|time| parse_timestamp(time))
                    .is_some_and(|published| published <= cutoff)
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, version, release)| (version.clone(), release))
        .ok_or_else(|| InstallError::Runtime {
            message: format!(
                "the npm registry has no release of {package} {PNPM_MAJOR} that's at least a day old"
            ),
            retryable: true,
        })?;
    Ok(PnpmRelease {
        version,
        platform,
        tarball: release.dist.tarball.clone(),
        integrity: release.dist.integrity.clone().unwrap_or_default(),
    })
}

/// Downloads `release`, checks it against its integrity hash (again after the host has),
/// unpacks it into `store`, and checks that the binary runs on its own before making it current.
pub(super) fn install(
    ctx: &ModuleContext,
    store: &VersionStore,
    release: &PnpmRelease,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<(), InstallError> {
    let label = format!("pnpm {}", release.version);
    let checksum = Checksum::Sri(release.integrity.clone());
    let archive = ctx.storage().cache_dir()?.join(DOWNLOADS_DIR).join(format!(
        "pnpm-exe.{}-{}.tgz",
        release.platform, release.version
    ));
    let reusable = archive.is_file()
        && verify_file(&archive, &checksum, cancel).is_ok_and(|matched| matched.is_ok());
    if !reusable {
        remove_path(&archive).map_err(io_error)?;
        let request = DownloadRequest::new(&release.tarball, &archive)
            .with_checksum(checksum.clone())
            .with_max_bytes(MAX_DOWNLOAD_BYTES);
        ctx.http()
            .download_file(
                request,
                &Phase::new(progress, format!("Downloading {label}")),
                cancel,
            )
            .map_err(|err| InstallError::download(&label, err))?;
    }
    // The binary is only ad-hoc signed, so the integrity hash is all there is to check.
    progress.report(ProgressReport::indeterminate(format!("Verifying {label}")));
    if let Err(actual) = verify_file(&archive, &checksum, cancel)? {
        let _ = remove_path(&archive);
        return Err(InstallError::VerificationFailed {
            name: label,
            reference: "the npm registry's integrity hash".to_owned(),
            expected: release.integrity.clone(),
            actual,
        });
    }

    let staged = store.stage(ctx, &release.version)?;
    archive::unpack(
        &archive,
        staged.path(),
        UnpackLimits::default(),
        &format!("Unpacking {label}"),
        progress,
        cancel,
    )
    .map_err(|err| InstallError::unpack(&label, err))?;
    // npm tarballs put everything in `package/`.
    let command = "package/pnpm".to_owned();
    if !make_runnable(staged.path(), command.as_ref()) {
        return Err(InstallError::MissingCommand {
            name: label,
            command,
        });
    }
    progress.report(ProgressReport::indeterminate(format!("Checking {label}")));
    let check = pnpm_command(ctx, &staged.path().join(&command), staged.path())?
        .with_arg("--version")
        .with_timeout_secs(RUN_CHECK_TIMEOUT_SECS);
    let output = ctx.process().run(check, cancel)?;
    let printed = output.stdout.trim();
    if !output.success() || printed.lines().last().map(str::trim) != Some(release.version.as_str())
    {
        return Err(InstallError::Runtime {
            message: format!(
                "{label} from the npm registry didn't run on this Mac: {}",
                if output.success() {
                    printed
                } else {
                    output.stderr.trim()
                }
            ),
            retryable: false,
        });
    }

    let installed = InstalledVersion::new(&release.version, command)
        .with_source(&release.tarball)
        .with_checksum(&release.integrity)
        .with_platform(release.platform);
    store.commit(ctx, staged, installed)?;
    let _ = remove_path(&archive);
    ctx.log().info(
        LOG_TARGET,
        &format!("installed {label} from {}", release.tarball),
    );
    Ok(())
}

fn pnpm_folder(ctx: &ModuleContext, name: &str) -> Result<PathBuf, ModuleError> {
    let dir = ctx.storage().cache_dir()?.join(PNPM_CACHE_DIR).join(name);
    fs::create_dir_all(&dir).map_err(io_error)?;
    Ok(dir)
}

/// Runs `program`, a pnpm binary, in `dir` with the environment Bruk gives every pnpm: its own
/// `PNPM_CONFIG_HOME`, so the user's global `config.yaml` and `auth.ini` aren't read, and no
/// `pnpm_config_*` or `npm_config_*` variables. `~/.npmrc` still applies, so private
/// registries and proxies keep working. Add the arguments.
pub(super) fn pnpm_command(
    ctx: &ModuleContext,
    program: &Path,
    dir: &Path,
) -> Result<ProcessSpec, ModuleError> {
    let home = pnpm_folder(ctx, "home")?;
    Ok(ProcessSpec::new(program)
        .with_current_dir(dir)
        .with_env("PNPM_CONFIG_HOME", home.display().to_string())
        .with_env_remove_prefix("pnpm_config_")
        .with_env_remove_prefix("npm_config_")
        .with_env_keep("PNPM_CONFIG_HOME"))
}

/// The `pnpm-workspace.yaml` for an install folder: Bruk's own store, no package-manager
/// switching, nothing published in the last day, and `node_version`'s `engines` enforced.
pub(super) fn workspace_settings(
    ctx: &ModuleContext,
    node_version: &str,
) -> Result<String, ModuleError> {
    let store = pnpm_folder(ctx, "store")?;
    // JSON strings are YAML strings too, which keeps any path safe to write.
    let quote = |value: &str| serde_json::Value::from(value).to_string();
    Ok(format!(
        "# Written by Bruk for this install. Bruk ignores changes to it.\n\
         pmOnFail: ignore\n\
         storeDir: {}\n\
         minimumReleaseAge: {MINIMUM_RELEASE_AGE_MINUTES}\n\
         nodeVersion: {}\n\
         engineStrict: true\n",
        quote(&store.display().to_string()),
        quote(node_version),
    ))
}

/// Why `pnpm install` failed, from what it printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PnpmFailure {
    /// `ERR_PNPM_UNSUPPORTED_ENGINE`: a package's `engines` don't accept the Node.js version.
    Engine(String),
    /// `ERR_PNPM_NO_MATURE_MATCHING_VERSION`: something was published less than a day ago. When
    /// it all will be a day old, if pnpm said when each package was published.
    TooNew {
        available_after_unix: Option<u64>,
    },
    Other {
        message: String,
        retryable: bool,
    },
}

/// Errors pnpm gives for a request that won't work however often it's tried.
const PERMANENT_ERRORS: &[&str] = &[
    "ERR_PNPM_NO_MATCHING_VERSION",
    "ERR_PNPM_FETCH_404",
    "ERR_PNPM_FETCH_401",
    "ERR_PNPM_FETCH_403",
    "ERR_PNPM_UNSUPPORTED_PLATFORM",
    "ERR_PNPM_BAD_PM_VERSION",
];

pub(crate) fn classify_failure(output: &ProcessOutput) -> PnpmFailure {
    let text = format!("{}\n{}", output.stdout, output.stderr);
    if text.contains("ERR_PNPM_UNSUPPORTED_ENGINE") {
        return PnpmFailure::Engine(summary(&text, "ERR_PNPM_UNSUPPORTED_ENGINE"));
    }
    if text.contains("ERR_PNPM_NO_MATURE_MATCHING_VERSION") {
        return PnpmFailure::TooNew {
            available_after_unix: latest_publication(&text)
                .map(|published| published + MINIMUM_RELEASE_AGE_MINUTES * 60),
        };
    }
    let code = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .find(|word| word.starts_with("ERR_PNPM_"));
    PnpmFailure::Other {
        message: match code {
            Some(code) => summary(&text, code),
            None => last_lines(&text),
        },
        retryable: !code.is_some_and(|code| PERMANENT_ERRORS.contains(&code)),
    }
}

/// The error's own lines after its code, without pnpm's box drawing or its `help:`.
fn summary(text: &str, code: &str) -> String {
    let after = text.split_once(code).map_or(text, |(_, after)| after);
    let lines: Vec<&str> = after
        .lines()
        .map(|line| {
            line.trim()
                .trim_start_matches(|c: char| "×╰─▶│├┬┴┼╭╮╯".contains(c) || c.is_whitespace())
                .trim()
        })
        .take_while(|line| !line.starts_with("help:"))
        .filter(|line| !line.is_empty() && *line != "installing dependencies")
        .collect();
    let joined = lines.join(" ");
    let message = if joined.is_empty() {
        code.to_owned()
    } else {
        joined
    };
    shorten(&message)
}

fn last_lines(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let start = lines.len().saturating_sub(3);
    let message = lines[start..].join(" ");
    if message.is_empty() {
        "it failed without saying why".to_owned()
    } else {
        shorten(&message)
    }
}

fn shorten(message: &str) -> String {
    const LIMIT: usize = 600;
    if message.chars().count() <= LIMIT {
        return message.to_owned();
    }
    let cut: String = message.chars().take(LIMIT).collect();
    format!("{cut}…")
}

/// The latest "was published at <time>" in pnpm's list of packages too new to install. pnpm
/// wraps its lines, sometimes inside a timestamp, so whitespace is dropped before reading.
fn latest_publication(text: &str) -> Option<u64> {
    const MARKER: &str = "publishedat";
    let squeezed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    squeezed
        .match_indices(MARKER)
        .filter_map(|(at, _)| {
            let rest = &squeezed[at + MARKER.len()..];
            let end = rest
                .find(|c: char| {
                    !(c.is_ascii_digit() || matches!(c, '-' | ':' | '.' | 'T' | 'Z' | '+'))
                })
                .unwrap_or(rest.len());
            parse_timestamp(&rest[..end])
        })
        .max()
}

#[cfg(test)]
mod tests {
    use factory_module_api::services::ProcessExit;

    use super::*;

    fn failed(stdout: &str) -> ProcessOutput {
        ProcessOutput::new(ProcessExit::exited(1), stdout, "")
    }

    #[test]
    fn engine_errors_keep_what_was_wanted() {
        let output = failed(
            "Error: ERR_PNPM_UNSUPPORTED_ENGINE\n\n  × installing dependencies\n  ╰─▶ Unsupported engine for bundle-name@4.1.1: wanted: {\"node\":\">=18\"}\n      (current: {\"node\":\"14.0.0\"})\n\n",
        );
        assert_eq!(
            classify_failure(&output),
            PnpmFailure::Engine(
                "Unsupported engine for bundle-name@4.1.1: wanted: {\"node\":\">=18\"} (current: {\"node\":\"14.0.0\"})".into()
            )
        );
    }

    #[test]
    fn releases_too_new_say_when_the_last_one_matures() {
        // As pnpm 12.21 prints it, wrapped at 80 columns.
        let output = failed(
            "Progress: resolved 0, reused 0, downloaded 1, added 0\nError: ERR_PNPM_NO_MATURE_MATCHING_VERSION\n\n  × installing dependencies\n  ╰─▶ 2 versions do not meet the minimumReleaseAge constraint:\n        @agentclientprotocol/codex-acp@2.13.0 was published at 2026-11-\n      29T10:23:26.599Z, within the minimumReleaseAge cutoff (2026-11-\n      28T12:00:00.000Z)\n        @openai/codex@0.173.0 was published at 2026-11-28T20:09:39.503Z,\n      within the minimumReleaseAge cutoff (2026-11-28T12:00:00.000Z)\n  help: Run the install interactively to approve these picks, add them to\n        minimumReleaseAgeExclude in pnpm-workspace.yaml, or wait for the\n        packages to mature.\n",
        );
        let published = parse_timestamp("2026-11-29T10:23:26.599Z").unwrap();
        assert_eq!(
            classify_failure(&output),
            PnpmFailure::TooNew {
                available_after_unix: Some(published + 86_400)
            }
        );
        assert_eq!(
            classify_failure(&failed("Error: ERR_PNPM_NO_MATURE_MATCHING_VERSION\n")),
            PnpmFailure::TooNew {
                available_after_unix: None
            }
        );
    }

    #[test]
    fn other_errors_say_whether_trying_again_can_help() {
        let missing = failed(
            "Error: ERR_PNPM_NO_MATCHING_VERSION\n\n  × No matching version found for @agentclientprotocol/codex-acp@9.9.9\n",
        );
        assert_eq!(
            classify_failure(&missing),
            PnpmFailure::Other {
                message: "No matching version found for @agentclientprotocol/codex-acp@9.9.9"
                    .into(),
                retryable: false,
            }
        );
        let offline = ProcessOutput::new(
            ProcessExit::exited(1),
            "",
            "Error: ERR_PNPM_META_FETCH_FAIL\n  × GET https://registry.npmjs.org/x: request failed, reason: getaddrinfo ENOTFOUND\n",
        );
        assert!(matches!(
            classify_failure(&offline),
            PnpmFailure::Other {
                retryable: true,
                ..
            }
        ));
        assert_eq!(
            classify_failure(&failed("")),
            PnpmFailure::Other {
                message: "it failed without saying why".into(),
                retryable: true,
            }
        );
    }

    #[test]
    fn platforms_use_npm_names() {
        let mac = HostInfo::new("1").with_os("macos").with_arch("aarch64");
        assert_eq!(platform(&mac), Some("darwin-arm64"));
        // Bruk runs on Apple silicon only, so a Mac on another architecture gets nothing.
        let other_mac = HostInfo::new("1").with_os("macos").with_arch("x86_64");
        assert_eq!(platform(&other_mac), None);
        assert_eq!(
            platform(&HostInfo::new("1").with_os("freebsd").with_arch("x86_64")),
            None
        );
    }
}
