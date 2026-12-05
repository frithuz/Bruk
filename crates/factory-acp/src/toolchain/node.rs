//! Bruk's own Node.js: the latest LTS release from nodejs.org, checked against the release's
//! `SHASUMS256.txt`.

use factory_module_api::{
    CancelToken, HostInfo, ModuleContext, ProgressReport, ProgressSink,
    services::{Checksum, DownloadRequest, HttpRequest, ProcessSpec},
};
use serde::Deserialize;

use super::{LOG_TARGET, NODE_MIN_MAJOR, version::Version};
use crate::{
    archive::{self, UnpackLimits},
    fsutil::{io_error, make_runnable, remove_path, verify_file},
    install::{DOWNLOADS_DIR, InstallError, InstalledVersion, VersionStore},
};

/// nodejs.org's list of every release.
pub const NODE_INDEX_URL: &str = "https://nodejs.org/dist/index.json";

/// Where Node.js releases come from, for a module's network capability.
pub const NODE_DIST_HOST: &str = "nodejs.org";

const NODE_DIST_URL: &str = "https://nodejs.org/dist";
const MAX_INDEX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
const RUN_CHECK_TIMEOUT_SECS: u64 = 120;

/// A Node.js release for this Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NodeRelease {
    /// `"26.13.1"`.
    pub(super) version: String,
    /// nodejs.org's name for the platform (`"darwin-arm64"`).
    pub(super) platform: &'static str,
    pub(super) url: String,
    pub(super) sha256: String,
}

impl NodeRelease {
    fn file_name(&self) -> String {
        format!("node-v{}-{}.tar.gz", self.version, self.platform)
    }

    /// The binary inside the unpacked archive.
    fn command(&self) -> String {
        format!("node-v{}-{}/bin/node", self.version, self.platform)
    }
}

/// The index's name for this Mac's tarball (`"osx-arm64-tar"`), and the tarball's platform.
fn platform(host: &HostInfo) -> Option<(&'static str, &'static str)> {
    Some(match (host.os.as_str(), host.arch.as_str()) {
        ("macos", "aarch64") => ("osx-arm64-tar", "darwin-arm64"),
        ("linux", "aarch64") => ("linux-arm64", "linux-arm64"),
        ("linux", "x86_64") => ("linux-x64", "linux-x64"),
        _ => return None,
    })
}

#[derive(Deserialize)]
struct IndexEntry {
    version: String,
    /// The LTS line's name (`"Krypton"`), or `false`.
    #[serde(default)]
    lts: serde_json::Value,
    #[serde(default)]
    files: Vec<String>,
}

/// The newest LTS release of Node.js 22 or later that nodejs.org has a tarball of for this Mac,
/// with its SHA-256 from the release's `SHASUMS256.txt`.
pub(super) fn latest_lts(
    ctx: &ModuleContext,
    cancel: &CancelToken,
) -> Result<NodeRelease, InstallError> {
    let host = ctx.host();
    let (index_file, platform) = platform(host).ok_or_else(|| InstallError::UnsupportedHost {
        os: host.os.clone(),
        arch: host.arch.clone(),
    })?;
    let index: Vec<IndexEntry> = ctx
        .http()
        .get(
            HttpRequest::get(NODE_INDEX_URL)
                .with_max_bytes(MAX_INDEX_BYTES)
                .with_timeout_secs(60),
            cancel,
        )
        .and_then(|response| response.error_for_status())
        .and_then(|response| response.json())
        .map_err(|err| InstallError::download("the list of Node.js releases", err))?;
    let version = index
        .iter()
        .filter(|entry| entry.lts.is_string() && entry.files.iter().any(|file| file == index_file))
        .filter_map(|entry| Version::parse(&entry.version))
        .filter(|version| version.is_release() && version.major >= NODE_MIN_MAJOR)
        .max()
        .ok_or_else(|| InstallError::Runtime {
            message: format!(
                "nodejs.org lists no LTS release of Node.js {NODE_MIN_MAJOR} or later for {platform}"
            ),
            retryable: false,
        })?
        .to_string();

    let sums_url = format!("{NODE_DIST_URL}/v{version}/SHASUMS256.txt");
    let file_name = format!("node-v{version}-{platform}.tar.gz");
    let sums = ctx
        .http()
        .get(HttpRequest::get(&sums_url).with_timeout_secs(60), cancel)
        .and_then(|response| response.error_for_status())
        .map_err(|err| InstallError::download(format!("Node.js {version}'s checksums"), err))?;
    let sums = sums
        .text()
        .map_err(|err| InstallError::download(format!("Node.js {version}'s checksums"), err))?;
    let sha256 = sums
        .lines()
        .find_map(|line| {
            let (hash, name) = line.trim().split_once(char::is_whitespace)?;
            (name.trim().trim_start_matches('*') == file_name).then(|| hash.trim().to_owned())
        })
        .filter(|hash| hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| InstallError::Runtime {
            message: format!("{sums_url} has no SHA-256 for {file_name}, so Bruk won't install it"),
            retryable: false,
        })?
        .to_ascii_lowercase();
    Ok(NodeRelease {
        url: format!("{NODE_DIST_URL}/v{version}/{file_name}"),
        version,
        platform,
        sha256,
    })
}

/// Downloads `release`, checks it against its SHA-256 (again after the host has), unpacks it
/// into `store`, and checks that it runs before making it current.
pub(super) fn install(
    ctx: &ModuleContext,
    store: &VersionStore,
    release: &NodeRelease,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<(), InstallError> {
    let label = format!("Node.js {}", release.version);
    let checksum = Checksum::Sha256Hex(release.sha256.clone());
    let archive = ctx
        .storage()
        .cache_dir()?
        .join(DOWNLOADS_DIR)
        .join(release.file_name());
    let reusable = archive.is_file()
        && verify_file(&archive, &checksum, cancel).is_ok_and(|matched| matched.is_ok());
    if !reusable {
        remove_path(&archive).map_err(io_error)?;
        let request = DownloadRequest::new(&release.url, &archive)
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
    progress.report(ProgressReport::indeterminate(format!("Verifying {label}")));
    if let Err(actual) = verify_file(&archive, &checksum, cancel)? {
        let _ = remove_path(&archive);
        return Err(InstallError::VerificationFailed {
            name: label,
            reference: "nodejs.org's SHASUMS256.txt".to_owned(),
            expected: release.sha256.clone(),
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
    let command = release.command();
    if !make_runnable(staged.path(), command.as_ref()) {
        return Err(InstallError::MissingCommand {
            name: label,
            command,
        });
    }
    // The first run is also when macOS checks the new binary, which takes a few seconds.
    progress.report(ProgressReport::indeterminate(format!("Checking {label}")));
    let check = ProcessSpec::new(staged.path().join(&command))
        .with_arg("--version")
        .with_current_dir(staged.path())
        .with_timeout_secs(RUN_CHECK_TIMEOUT_SECS);
    let output = ctx.process().run(check, cancel)?;
    let printed = output.stdout.trim();
    if !output.success()
        || Version::parse(printed).map(|v| v.to_string()) != Some(release.version.clone())
    {
        return Err(InstallError::Runtime {
            message: format!(
                "{label} from nodejs.org didn't run on this Mac: {}",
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
        .with_source(&release.url)
        .with_checksum(checksum.to_string())
        .with_platform(release.platform);
    store.commit(ctx, staged, installed)?;
    let _ = remove_path(&archive);
    ctx.log().info(
        LOG_TARGET,
        &format!("installed {label} from {}", release.url),
    );
    Ok(())
}

/// Reports progress under a phase of its own.
pub(super) struct Phase<'a> {
    inner: &'a dyn ProgressSink,
    phase: String,
}

impl<'a> Phase<'a> {
    pub(super) fn new(inner: &'a dyn ProgressSink, phase: String) -> Self {
        Self { inner, phase }
    }
}

impl ProgressSink for Phase<'_> {
    fn report(&self, mut report: ProgressReport) {
        report.phase.clone_from(&self.phase);
        self.inner.report(report);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tarballs_are_named_for_the_platform() {
        let mac = HostInfo::new("1").with_os("macos").with_arch("aarch64");
        assert_eq!(platform(&mac), Some(("osx-arm64-tar", "darwin-arm64")));
        // Bruk runs on Apple silicon only, so a Mac on another architecture gets nothing.
        let other_mac = HostInfo::new("1").with_os("macos").with_arch("x86_64");
        assert_eq!(platform(&other_mac), None);
        let windows = HostInfo::new("1").with_os("windows").with_arch("x86_64");
        assert_eq!(platform(&windows), None);
        let release = NodeRelease {
            version: "26.13.1".into(),
            platform: "darwin-arm64",
            url: String::new(),
            sha256: String::new(),
        };
        assert_eq!(release.file_name(), "node-v26.13.1-darwin-arm64.tar.gz");
        assert_eq!(release.command(), "node-v26.13.1-darwin-arm64/bin/node");
    }
}
