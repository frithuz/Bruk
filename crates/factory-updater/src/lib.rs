//! Native Shell (`nsh-updater`) self-update engine for packaged macOS builds.
//!
//! `nsh package --target macos --sign -` writes `Contents/Resources/nsh/assets/nsh-updater.json`
//! from `nsh.json`'s `"updater"` section. At runtime this module:
//!
//! 1. Reads that shipped configuration and checks `releases/latest/download/latest.json`
//!    and its signature `latest.json.sig` against the configuration's `publicKey`, via `ureq`
//!    with the OS certificate verifier (`RootCerts::PlatformVerifier`). The signature comes from
//!    the release GitHub redirected the manifest to, and the manifest names the archive in that
//!    release too, so a release published during a check can't mix its files in.
//! 2. Streams the verified `.tar.gz` update archive to a cache file while checking size
//!    and SHA-256 incrementally with `nsh_updater::Download`.
//! 3. Checks that the app in the archive satisfies the running app's own designated
//!    requirement, which names Bruk's Developer ID team (`signer`).
//! 4. Swaps the contents of `Bruk.app` via `nsh_updater::install::Installation` before
//!    restart or on quit. The bundle directory stays in place unless its name changes.
//!
//! The release job puts the key in `nsh.json` and refuses to build without one. A bundle without
//! it would take any manifest, so it neither checks for updates nor installs them.
//!
//! Bruk Dev never reads that file, including in a locally packaged build. All entry
//! points consult the channel compiled into the binary before doing any work.

use std::{
    fs::{self, OpenOptions},
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use factory_types::Channel;
use nsh_updater::{
    Available, CONFIG_ASSET, Config, Download, SIGNATURE,
    install::{Installation, Staged},
};

mod identity;
mod signer;

pub use identity::validate_identity;

pub const DEV_BUILD_REASON: &str = "Rebuild Bruk Dev from your checkout to update it.";

pub const fn updates_enabled() -> bool {
    Channel::current().updates_enabled()
}

fn require_release() -> Result<(), String> {
    if updates_enabled() {
        Ok(())
    } else {
        Err(DEV_BUILD_REASON.to_owned())
    }
}

/// The hosts update checks and downloads reach when `nsh.json`'s `updater.github` names the
/// release source, as it does for Bruk: `github.com` for `releases/latest/download/…`, and the
/// storage GitHub redirects release assets to. Bruk's Internet Access Policy
/// (`assets/InternetAccessPolicy.plist`) has to name each one, which `factory-app`'s
/// `tests/flows/internet_access_policy.rs` checks.
pub const NETWORK_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// Maximum manifest size accepted over HTTP (1 MiB, matching `nsh-core`).
const MAX_MANIFEST_BYTES: usize = 1 << 20;
/// Maximum detached signature size accepted over HTTP (64 KiB).
const MAX_SIGNATURE_BYTES: usize = 64 * 1024;
/// Maximum number of HTTP redirects followed for manifest or asset downloads.
const MAX_REDIRECTS: usize = 10;
/// Streaming read buffer size (64 KiB).
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;
/// Minimum interval between UI progress callbacks during download.
const PROGRESS_THROTTLE: Duration = Duration::from_millis(80);
/// How long each part of an update request may take, so a server that goes quiet fails the
/// check or download with an error instead of leaving it running for good.
const HTTP_TIMEOUTS: HttpTimeouts = HttpTimeouts {
    resolve: Duration::from_secs(15),
    connect: Duration::from_secs(15),
    send_request: Duration::from_secs(15),
    recv_response: Duration::from_secs(30),
    per_read: Duration::from_secs(30),
    small_file: Duration::from_secs(60),
    download: Duration::from_secs(60 * 60),
};
/// Version of every build that is not a release. `nsh.json` stays at `0.0.0` on `main` and only
/// the release workflow stamps a real version into it (`scripts/stamp-version.sh`), so a bundle
/// packaged locally carries this version and every published release would look newer.
const DEV_BUILD_VERSION: &str = "0.0.0";
/// Reason shown when a check is skipped because the bundle has no key to check manifests with.
const NO_PUBLIC_KEY_REASON: &str =
    "Update checks are off in builds that have no key to verify updates with.";

/// Metadata for an available newer release on GitHub Releases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: String,
    pub notes: Option<String>,
    pub url: String,
    pub sha256: Option<String>,
    pub size: Option<u64>,
    pub can_install: bool,
    pub install_blocked_reason: Option<String>,
}

/// Reactive UI state of the application auto-updater.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdaterState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        current_version: String,
    },
    Available(AvailableUpdate),
    Downloading {
        update: AvailableUpdate,
        received: u64,
        total: Option<u64>,
    },
    ReadyToRestart {
        version: String,
        notes: Option<String>,
        archive_path: PathBuf,
    },
    Installing {
        version: String,
    },
    StagedOnQuit {
        version: String,
    },
    Unavailable(String),
    Error(String),
}

impl UpdaterState {
    /// Whether a background check, download, or install is currently running.
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading { .. } | Self::Installing { .. }
        )
    }

    /// Download progress as a 0–100 percentage when total size is known.
    pub fn download_percent(&self) -> Option<u8> {
        let Self::Downloading {
            received,
            total: Some(total),
            ..
        } = self
        else {
            return None;
        };
        if *total == 0 {
            return None;
        }
        let pct = ((*received as f64 / *total as f64) * 100.0).clamp(0.0, 100.0);
        Some(pct.round() as u8)
    }
}

/// Outcome of a single update check against the configured release source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// Running outside a packaged `.app` bundle (e.g. `cargo run` or tests).
    Unavailable(String),
    /// Running version is equal to or newer than the latest release.
    UpToDate { current_version: String },
    /// A newer version is published for this platform.
    Available(AvailableUpdate),
}

struct ShippedConfig {
    raw: Vec<u8>,
    config: Config,
    exe: PathBuf,
}

struct PendingOnQuit {
    version: String,
    /// The executable this Bruk runs from, in the bundle the update replaces.
    exe: PathBuf,
    staged: Staged,
    archive_path: PathBuf,
}

static STAGED_ON_QUIT: Mutex<Option<PendingOnQuit>> = Mutex::new(None);
static DOWNLOAD_SEQ: AtomicU64 = AtomicU64::new(0);

/// Returns the running Bruk version: the packaged `nsh-updater.json` version when running
/// inside a packaged `.app` bundle, or `CARGO_PKG_VERSION` in dev/test builds.
pub fn current_version() -> String {
    // Rendering Settings should never run plutil or read the bundle on every redraw.
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION
        .get_or_init(|| {
            load_shipped_config()
                .ok()
                .flatten()
                .map(|shipped| shipped.config.version)
                .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
        })
        .clone()
}

/// Whether this process is running from a packaged `.app` bundle with an embedded
/// `nsh-updater.json` configuration.
pub fn has_packaged_updater_config() -> bool {
    updates_enabled()
        && std::env::current_exe()
            .ok()
            .and_then(|exe| shipped_config_path_for_exe(&exe))
            .is_some_and(|path| path.is_file())
}

/// Resolves `<Name>.app/Contents/Resources/nsh/assets/nsh-updater.json` from a bundle executable.
pub fn shipped_config_path_for_exe(exe: &Path) -> Option<PathBuf> {
    let macos_dir = exe.parent()?;
    let contents_dir = macos_dir.parent()?;
    let bundle_dir = contents_dir.parent()?;
    if cfg!(target_os = "macos")
        && bundle_dir
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
    {
        return Some(
            contents_dir
                .join("Resources")
                .join("nsh")
                .join("assets")
                .join(CONFIG_ASSET),
        );
    }
    None
}

fn load_shipped_config() -> Result<Option<ShippedConfig>, String> {
    if !updates_enabled() {
        return Ok(None);
    }
    let Ok(exe) = std::env::current_exe() else {
        return Ok(None);
    };
    let Some(path) = shipped_config_path_for_exe(&exe) else {
        return Ok(None);
    };
    validate_identity(&exe, Channel::current())?;
    let raw = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(format!(
                "Could not read bundled updater configuration ({}): {err}",
                path.display()
            ));
        }
    };
    let config = Config::parse(&raw).map_err(|err| format!("Invalid updater config: {err}"))?;
    if config.id != Channel::current().identifier()
        || config.name.as_deref() != Some(Channel::current().name())
    {
        return Err("The update configuration belongs to a different app.".into());
    }
    Ok(Some(ShippedConfig { raw, config, exe }))
}

/// Formats a byte count for display in the download UI (e.g. `14.2 MB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Checks GitHub Releases (or any configured manifest source in `nsh-updater.json`) for a
/// newer version of Bruk. Blocking; call from a background thread.
pub fn check_for_update() -> Result<CheckOutcome, String> {
    if !updates_enabled() {
        return Ok(CheckOutcome::Unavailable(DEV_BUILD_REASON.to_owned()));
    }
    let Some(shipped) = load_shipped_config()? else {
        return Ok(CheckOutcome::Unavailable(
            "Auto-updates are only available in packaged Bruk.app releases.".to_owned(),
        ));
    };
    if let Some(reason) = why_updates_are_off(&shipped.config) {
        return Ok(CheckOutcome::Unavailable(reason.to_owned()));
    }

    let installation = Installation::of(&shipped.exe, &shipped.config.id, &shipped.raw);
    if let Some(inst) = &installation {
        inst.remove_leftovers();
    }

    let platform = nsh_updater::platform();
    check_with_config(
        http_client(),
        &shipped.config,
        &platform,
        installation.as_ref(),
        &shipped.exe,
    )
}

/// Why a packaged bundle doesn't check for updates, if it doesn't: it's a development build, or it
/// has no key to check manifests with, so it would take any.
fn why_updates_are_off(config: &Config) -> Option<&'static str> {
    if is_dev_build(config) {
        Some(DEV_BUILD_REASON)
    } else if config.public_key.is_none() {
        Some(NO_PUBLIC_KEY_REASON)
    } else {
        None
    }
}

/// Whether the bundle was packaged without a release version stamped into it.
fn is_dev_build(config: &Config) -> bool {
    config.version == DEV_BUILD_VERSION
}

/// Refuses to `action` an update in a bundle with no key to check manifests with, as its update
/// check would have taken any manifest, and so any archive.
fn require_public_key(config: &Config, action: &str) -> Result<(), String> {
    match config.public_key {
        Some(_) => Ok(()),
        None => Err(format!(
            "Cannot {action}: this build has no key to verify updates with."
        )),
    }
}

/// The `.app` bundle a bundle executable is in (`<Name>.app/Contents/MacOS/<exe>`).
fn bundle_of_exe(exe: &Path) -> Option<&Path> {
    exe.parent()?.parent()?.parent()
}

/// Checks that the app in `archive` is signed as the running one is (`signer`).
fn check_update_signer(shipped: &ShippedConfig, archive: &Path) -> Result<(), String> {
    let running_app = bundle_of_exe(&shipped.exe)
        .ok_or_else(|| "Cannot locate the installed Bruk.app bundle.".to_owned())?;
    signer::check_update_signed_like(archive, running_app)
}

fn check_with_config(
    http: &HttpClient,
    config: &Config,
    platform: &str,
    installation: Option<&Installation>,
    exe: &Path,
) -> Result<CheckOutcome, String> {
    let manifest_url = config.manifest_url();
    let manifest = http_get_bytes(http, &manifest_url, MAX_MANIFEST_BYTES)
        .map_err(|err| format!("Could not check for updates: {err}"))?;

    let sig_bytes = match signature_url(config, &manifest.urls) {
        Some(sig_url) => Some(
            http_get_bytes(http, &sig_url, MAX_SIGNATURE_BYTES)
                .map_err(|err| format!("Could not download update signature: {err}"))?
                .content,
        ),
        None => None,
    };

    let available = config
        .check(&manifest.content, sig_bytes.as_deref(), platform)
        .map_err(|err| format!("Update check failed: {err}"))?;

    let Some(available) = available else {
        return Ok(CheckOutcome::UpToDate {
            current_version: config.version.clone(),
        });
    };

    Ok(CheckOutcome::Available(to_available_update(
        available,
        installation,
        exe,
    )))
}

/// Where the manifest's signature is, when the configuration has a key to check it with: next to
/// the manifest in the release it came from. GitHub redirects
/// `releases/latest/download/latest.json` to `releases/download/<tag>/latest.json`, and that on to
/// storage of its own, so this is next to the last of `manifest_urls` (the URL asked for, then
/// each redirect's) that still has the manifest's file name. `Config::signature_url` would ask
/// `releases/latest` again, which a release published in between points elsewhere.
fn signature_url(config: &Config, manifest_urls: &[String]) -> Option<String> {
    config.public_key.as_ref()?;
    let asked = config.manifest_url();
    let name = file_name(&asked);
    let manifest_url = manifest_urls
        .iter()
        .rev()
        .find(|url| file_name(url) == name)
        .map_or(asked.as_str(), String::as_str);
    Some(resolve_url(manifest_url, SIGNATURE))
}

/// The last segment of `url`'s path: `latest.json` in `https://host/download/v1/latest.json?a=b`.
fn file_name(url: &str) -> &str {
    let path_end = url.find(['?', '#']).unwrap_or(url.len());
    url[..path_end].rsplit('/').next().unwrap_or_default()
}

fn to_available_update(
    available: Available,
    installation: Option<&Installation>,
    exe: &Path,
) -> AvailableUpdate {
    let translocated = exe.to_string_lossy().contains("/AppTranslocation/");
    let (can_install, install_blocked_reason) = if translocated {
        (
            false,
            Some("Move Bruk.app into /Applications to install updates automatically.".to_owned()),
        )
    } else if available.sha256.is_none() {
        (false, None)
    } else if let Some(inst) = installation {
        if inst.can_install() {
            (true, None)
        } else {
            (
                false,
                Some(
                    "Bruk cannot write to its installation folder. Download the update manually."
                        .to_owned(),
                ),
            )
        }
    } else {
        (false, None)
    };

    AvailableUpdate {
        version: available.version,
        notes: available.notes,
        url: available.url,
        sha256: available.sha256,
        size: available.size,
        can_install,
        install_blocked_reason,
    }
}

/// Downloads and verifies the release archive into Bruk's cache directory.
/// Blocking; call from a background thread.
pub fn download_update(
    update: &AvailableUpdate,
    on_progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let shipped =
        load_shipped_config()?.ok_or_else(|| "No Release update configuration.".to_owned())?;
    if let Some(reason) = why_updates_are_off(&shipped.config) {
        return Err(reason.to_owned());
    }
    let dir = updates_cache_dir()?;
    download_update_into(http_client(), update, &dir, on_progress)
}

/// Where update archives are downloaded to: in Bruk's folder in the platform's cache folder, which
/// a reset deletes.
pub fn updates_cache_dir() -> Result<PathBuf, String> {
    require_release()?;
    let base = dirs::cache_dir()
        .or_else(|| Some(std::env::temp_dir()))
        .ok_or_else(|| "Could not resolve cache directory for update downloads.".to_owned())?;
    Ok(base.join(Channel::current().identifier()).join("updates"))
}

fn download_update_into(
    http: &HttpClient,
    update: &AvailableUpdate,
    dir: &Path,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let sha256 = update
        .sha256
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "This update does not include a verifiable archive.".to_owned())?;

    fs::create_dir_all(dir).map_err(|err| {
        format!(
            "Could not prepare updates directory {}: {err}",
            dir.display()
        )
    })?;

    let seq = DOWNLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    let archive_path = dir.join(format!("download-{}-{seq}.tar.gz", std::process::id()));

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&archive_path)
        .map_err(|err| format!("Could not create download file: {err}"))?;

    let result = (|| -> Result<(), String> {
        let response = http_get_response(http, &update.url, http.download_limit)?.content;
        let header_len = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let total = update.size.or(header_len);

        let mut reader = response.into_body().into_reader();
        let mut verifier = Download::new(sha256, update.size);
        let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
        let mut last_emit = None;
        let mut received = 0u64;

        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|err| format!("Download interrupted: {}", describe_read_error(&err)))?;
            if n == 0 {
                break;
            }
            let chunk = &buf[..n];
            received = verifier
                .update(chunk)
                .map_err(|err| format!("Update verification failed: {err}"))?;
            file.write_all(chunk)
                .map_err(|err| format!("Could not write downloaded update: {err}"))?;
            if progress_due(last_emit, Instant::now()) {
                on_progress(received, total);
                last_emit = Some(Instant::now());
            }
        }

        file.flush()
            .map_err(|err| format!("Could not flush downloaded update: {err}"))?;
        verifier
            .finish()
            .map_err(|err| format!("Update checksum verification failed: {err}"))?;
        on_progress(received, total);
        Ok(())
    })();

    if let Err(err) = result {
        let _ = fs::remove_file(&archive_path);
        return Err(err);
    }

    Ok(archive_path)
}

/// Whether a download's progress is due to be reported at `now`, `last_emit` being when it last
/// was: at once the first time, then once `PROGRESS_THROTTLE` has passed. It never subtracts from
/// an `Instant`, which panics when the clock started less than that long ago.
fn progress_due(last_emit: Option<Instant>, now: Instant) -> bool {
    last_emit.is_none_or(|last| now.saturating_duration_since(last) >= PROGRESS_THROTTLE)
}

/// Replaces the installed `Bruk.app` with the downloaded archive, invoking `before_swap` right
/// before replacing the bundle (e.g. `nsh_core::restart::remember_program`) so the caller can
/// immediately restart into the updated binary. Refuses in a bundle with no key to check manifests
/// with, and refuses an app that isn't signed as the running one is (`signer`).
///
/// Gives the new app's bundle when the update renamed it: the one `before_swap` remembered is gone
/// then, so a restart has to open this one (`open_once_this_process_exits`).
/// Blocking; call from a background thread.
pub fn install_downloaded_update(
    archive_path: &Path,
    before_swap: impl FnOnce(),
) -> Result<Option<PathBuf>, String> {
    let shipped = load_shipped_config()?.ok_or_else(|| {
        "Cannot install update: Bruk is not running from a packaged .app bundle.".to_owned()
    })?;
    install_shipped_update(&shipped, archive_path, before_swap)
}

/// As `install_downloaded_update`, but asks `may_swap` once the new app is unpacked and checked,
/// right before the swap. Its error leaves the installed app as it is and is returned unchanged.
/// Blocking.
pub fn install_downloaded_update_if(
    archive_path: &Path,
    may_swap: impl FnOnce() -> Result<(), String>,
) -> Result<Option<PathBuf>, String> {
    let shipped = load_shipped_config()?.ok_or_else(|| {
        "Cannot install update: Bruk is not running from a packaged .app bundle.".to_owned()
    })?;
    install_shipped_update_if(&shipped, archive_path, may_swap)
}

fn install_shipped_update(
    shipped: &ShippedConfig,
    archive_path: &Path,
    before_swap: impl FnOnce(),
) -> Result<Option<PathBuf>, String> {
    install_shipped_update_if(shipped, archive_path, || {
        before_swap();
        Ok(())
    })
}

fn install_shipped_update_if(
    shipped: &ShippedConfig,
    archive_path: &Path,
    may_swap: impl FnOnce() -> Result<(), String>,
) -> Result<Option<PathBuf>, String> {
    require_public_key(&shipped.config, "install update")?;
    let installation = Installation::of(&shipped.exe, &shipped.config.id, &shipped.raw)
        .ok_or_else(|| "Cannot locate the installed Bruk.app bundle.".to_owned())?;

    check_update_signer(shipped, archive_path)
        .map_err(|err| format!("Could not install update: {err}"))?;

    // A refused candidate must not discard an earlier, valid staged update.
    clear_staged_update();

    let staged = installation
        .stage(archive_path)
        .map_err(|err| format!("Could not install update: {err}"))?;

    // The caller captures the original bundle path BEFORE swapping directories, since renaming the
    // running `.app` causes `current_exe()` to point at the moved/deleted bundle.
    may_swap()?;

    let new_exe = staged
        .finish()
        .map_err(|err| format!("Could not install update: {err}"))?;

    let _ = fs::remove_file(archive_path);
    Ok(renamed_bundle(&shipped.exe, &new_exe))
}

/// The bundle of the updated app, whose executable is `new_exe`, when it isn't where the one that
/// was running from `old_exe` is: nsh-updater puts an app the update renamed beside the old one's
/// place, under its new name.
fn renamed_bundle(old_exe: &Path, new_exe: &Path) -> Option<PathBuf> {
    let new = bundle_of_exe(new_exe)?;
    (bundle_of_exe(old_exe) != Some(new)).then(|| new.to_owned())
}

/// Opens the app at `bundle` once this process has exited, for a restart after an update that
/// renamed the app. nsh's own restart opens the bundle it remembered from before the update, and
/// offers no way to name another, so it opens nothing once that one is gone.
pub fn open_once_this_process_exits(bundle: &Path) -> Result<(), String> {
    require_release()?;
    identity::validate_candidate(bundle)?;
    run_once_process_exits(
        std::process::id(),
        Path::new("/usr/bin/open"),
        ["-n"],
        bundle,
    )
    .map(drop)
    .map_err(|err| format!("could not start {} again: {err}", bundle.display()))
}

/// Starts a shell that runs `program` with `args` and `path` once process `pid` is gone, or after
/// ten seconds if it hangs as it exits, as nsh's restart waits.
fn run_once_process_exits<const N: usize>(
    pid: u32,
    program: &Path,
    args: [&str; N],
    path: &Path,
) -> std::io::Result<std::process::Child> {
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};

    const WAIT_THEN_RUN: &str = "i=0; while kill -0 \"$0\" 2>/dev/null && [ $i -lt 100 ]; \
                                 do sleep 0.1; i=$((i+1)); done; exec \"$@\"";
    Command::new("/bin/sh")
        .args(["-c", WAIT_THEN_RUN, &pid.to_string()])
        .arg(program)
        .args(args)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Out of the terminal's process group, so a Ctrl+C for this process doesn't stop the wait.
        .process_group(0)
        .spawn()
}

/// Unpacks and verifies the downloaded archive next to `Bruk.app` so it can be swapped in
/// cleanly when the user quits (`finish_staged_update_on_quit`). Refuses as
/// `install_downloaded_update` does.
/// Blocking; call from a background thread.
pub fn stage_downloaded_update_for_quit(
    version: String,
    archive_path: PathBuf,
) -> Result<(), String> {
    let shipped = load_shipped_config()?.ok_or_else(|| {
        "Cannot stage update: Bruk is not running from a packaged .app bundle.".to_owned()
    })?;
    stage_shipped_update(&shipped, version, archive_path)
}

fn stage_shipped_update(
    shipped: &ShippedConfig,
    version: String,
    archive_path: PathBuf,
) -> Result<(), String> {
    require_public_key(&shipped.config, "stage update")?;
    let installation = Installation::of(&shipped.exe, &shipped.config.id, &shipped.raw)
        .ok_or_else(|| "Cannot locate the installed Bruk.app bundle.".to_owned())?;

    check_update_signer(shipped, &archive_path)
        .map_err(|err| format!("Could not stage update for quit: {err}"))?;

    let staged = installation
        .stage(&archive_path)
        .map_err(|err| format!("Could not stage update for quit: {err}"))?;

    let mut guard = STAGED_ON_QUIT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(PendingOnQuit {
        version,
        exe: shipped.exe.clone(),
        staged,
        archive_path,
    });
    Ok(())
}

/// Drops any pending staged-on-quit update (which removes its staging directory on drop).
pub fn clear_staged_update() {
    if !updates_enabled() {
        return;
    }
    let previous = STAGED_ON_QUIT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    drop(previous);
}

/// Completes a staged-on-quit update when the app exits, invoking `before_swap` right before
/// swapping the bundle in place. Gives the new app's bundle when the update renamed it, as
/// `install_downloaded_update` does. Safe to call unconditionally from
/// `nsh_core::element::desktop::on_app_quit`.
pub fn finish_staged_update_on_quit(before_swap: impl FnOnce()) -> Option<PathBuf> {
    if !updates_enabled() {
        return None;
    }
    finish_pending_update(before_swap)
}

fn finish_pending_update(before_swap: impl FnOnce()) -> Option<PathBuf> {
    let pending = STAGED_ON_QUIT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    let PendingOnQuit {
        version,
        exe,
        staged,
        archive_path,
    } = pending?;

    // A different app might have been moved into the original location while we waited.
    if let Err(err) = validate_identity(&exe, Channel::Release) {
        log::error!(target: "bruk::app", "updater.install_failed on_quit=true err={err}");
        return None;
    }
    before_swap();
    let renamed = match staged.finish() {
        Ok(new_exe) => {
            log::info!(target: "bruk::app", "updater.installed version={version} on_quit=true");
            renamed_bundle(&exe, &new_exe)
        }
        Err(err) => {
            log::error!(target: "bruk::app", "updater.install_failed version={version} on_quit=true err={err}");
            None
        }
    };
    let _ = fs::remove_file(archive_path);
    renamed
}

/// How long each part of an update request may take.
#[derive(Debug, Clone, Copy)]
struct HttpTimeouts {
    /// Looking up the server's host name.
    resolve: Duration,
    /// Connecting to the server, TLS handshake included.
    connect: Duration,
    /// Sending the request headers.
    send_request: Duration,
    /// Waiting for the response headers.
    recv_response: Duration,
    /// Waiting for each read of the response, so a body that stops arriving fails.
    per_read: Duration,
    /// The whole of a manifest or signature fetch, redirects included. Those files are small, so
    /// this also ends one that trickles in too slowly for `per_read` to notice.
    small_file: Duration,
    /// The whole of an archive download, redirects included. Large, so a slow but healthy download
    /// finishes; `per_read` is what catches one that stalls.
    download: Duration,
}

/// The HTTP agent update requests go through, and how long a whole request may take.
struct HttpClient {
    agent: ureq::Agent,
    small_file_limit: Duration,
    download_limit: Duration,
}

impl HttpClient {
    fn new(timeouts: HttpTimeouts) -> Self {
        let agent = ureq::Agent::config_builder()
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_resolve(Some(timeouts.resolve))
            .timeout_connect(Some(timeouts.connect))
            .timeout_send_request(Some(timeouts.send_request))
            .timeout_recv_response(Some(timeouts.recv_response))
            .timeout_per_read(Some(timeouts.per_read))
            // Each request sets its own; this only bounds one that doesn't.
            .timeout_global(Some(timeouts.download))
            .build()
            .into();
        Self {
            agent,
            small_file_limit: timeouts.small_file,
            download_limit: timeouts.download,
        }
    }
}

fn http_client() -> &'static HttpClient {
    static CLIENT: OnceLock<HttpClient> = OnceLock::new();
    CLIENT.get_or_init(|| HttpClient::new(HTTP_TIMEOUTS))
}

/// What timed out, in words.
fn describe_timeout(timeout: ureq::Timeout) -> String {
    match timeout {
        ureq::Timeout::PerRead => "the server stopped sending data".to_owned(),
        ureq::Timeout::Global => "the server took too long to send it".to_owned(),
        ureq::Timeout::Resolve => "looking up the server took too long".to_owned(),
        ureq::Timeout::Connect => "connecting to the server took too long".to_owned(),
        ureq::Timeout::SendRequest => "sending the request took too long".to_owned(),
        ureq::Timeout::RecvResponse => "the server took too long to answer".to_owned(),
        other => format!("timed out ({other})"),
    }
}

fn describe_http_error(err: &ureq::Error) -> String {
    match err {
        ureq::Error::Timeout(timeout) => describe_timeout(*timeout),
        other => other.to_string(),
    }
}

/// A failed read of a response body, which carries the request's error when it timed out.
fn describe_read_error(err: &std::io::Error) -> String {
    match err
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ureq::Error>())
    {
        Some(inner) => describe_http_error(inner),
        None => err.to_string(),
    }
}

fn check_allowed_url(url: &str) -> Result<(), String> {
    let loopback = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|prefix| {
            url.strip_prefix(prefix)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
        });
    if url.starts_with("https://") || loopback {
        Ok(())
    } else {
        Err(format!("Refusing insecure update URL: {url}"))
    }
}

/// What a fetch got, and the URLs it went through: the one asked for, then each redirect's target.
#[derive(Debug)]
struct Fetched<T> {
    content: T,
    urls: Vec<String>,
}

/// Fetches `url`, following redirects. Reading the body has to finish within `limit` of the start
/// too, redirects included.
fn http_get_response(
    http: &HttpClient,
    url: &str,
    limit: Duration,
) -> Result<Fetched<ureq::http::Response<ureq::Body>>, String> {
    let user_agent = format!("Bruk/{}", current_version());
    follow_redirects(url, limit, Instant::now, |current, remaining| {
        http.agent
            .get(current)
            .header("User-Agent", &user_agent)
            .config()
            .timeout_global(Some(remaining))
            .build()
            .call()
            .map_err(|err| format!("Network request failed: {}", describe_http_error(&err)))
    })
}

fn follow_redirects<T>(
    url: &str,
    limit: Duration,
    now: impl Fn() -> Instant,
    mut get: impl FnMut(&str, Duration) -> Result<ureq::http::Response<T>, String>,
) -> Result<Fetched<ureq::http::Response<T>>, String> {
    let deadline = now() + limit;
    let mut current = url.to_owned();
    let mut urls = vec![current.clone()];

    for _ in 0..=MAX_REDIRECTS {
        check_allowed_url(&current)?;
        let Some(remaining) = remaining_budget(deadline, now()) else {
            return Err(format!(
                "Network request failed: {}",
                describe_timeout(ureq::Timeout::Global)
            ));
        };
        let response = get(&current, remaining)?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| format!("Redirect ({status}) without Location header"))?;
            current = resolve_url(&current, location);
            urls.push(current.clone());
            continue;
        }
        if !status.is_success() {
            return Err(format!("Server returned HTTP {}", status.as_u16()));
        }
        return Ok(Fetched {
            content: response,
            urls,
        });
    }

    Err("Too many HTTP redirects while fetching update.".to_owned())
}

/// What is left at `now` of a fetch's time limit that ends at `deadline`, so each hop of its
/// redirects gets only what the hops before it left; `None` once nothing is.
fn remaining_budget(deadline: Instant, now: Instant) -> Option<Duration> {
    Some(deadline.saturating_duration_since(now)).filter(|remaining| !remaining.is_zero())
}

/// `location` as an absolute URL: as it is when it is one, else relative to `base`.
fn resolve_url(base: &str, location: &str) -> String {
    if location.contains("://") {
        return location.to_owned();
    }
    if location.starts_with('/')
        && let Some(scheme_end) = base.find("://")
    {
        let authority_start = scheme_end + 3;
        let authority_end = base[authority_start..]
            .find('/')
            .map(|offset| authority_start + offset)
            .unwrap_or(base.len());
        return format!("{}{location}", &base[..authority_end]);
    }
    let path_end = base.find(['?', '#']).unwrap_or(base.len());
    match base[..path_end].rfind('/') {
        Some(slash) => format!("{}{location}", &base[..=slash]),
        None => location.to_owned(),
    }
}

fn http_get_bytes(
    http: &HttpClient,
    url: &str,
    max_bytes: usize,
) -> Result<Fetched<Vec<u8>>, String> {
    let Fetched { content, urls } = http_get_response(http, url, http.small_file_limit)?;
    let mut reader = content.into_body().into_reader();
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf).map_err(|err| {
            format!(
                "Failed reading response body: {}",
                describe_read_error(&err)
            )
        })?;
        if n == 0 {
            break;
        }
        if out.len() + n > max_bytes {
            return Err(format!(
                "Response exceeded maximum size ({max_bytes} bytes)"
            ));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(Fetched { content: out, urls })
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        io::{BufRead, BufReader},
        net::{SocketAddr, TcpListener, TcpStream},
        sync::{Arc, mpsc},
        thread,
    };

    use tempfile::TempDir;

    use super::*;

    const TEST_SECRET_KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
    const TEST_PUBLIC_KEY: &str = "iojj3XQJ8ZX9UtstPLpdcspnCb8dlBIb83SIAbQPb1w=";

    #[derive(Clone)]
    struct TestResponse {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    fn start_test_server(
        routes: HashMap<String, TestResponse>,
        expected_requests: usize,
    ) -> (String, thread::JoinHandle<()>) {
        let (listener, base) = bind_test_server();
        (base, serve_test_routes(listener, routes, expected_requests))
    }

    /// A listener on a free local port, and its base URL, for routes that need to name it.
    fn bind_test_server() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        (listener, format!("http://{addr}"))
    }

    /// Answers `expected_requests` requests on `listener` from `routes`, by path and query.
    fn serve_test_routes(
        listener: TcpListener,
        routes: HashMap<String, TestResponse>,
        expected_requests: usize,
    ) -> thread::JoinHandle<()> {
        let routes = Arc::new(routes);
        thread::spawn(move || {
            for _ in 0..expected_requests {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_owned();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                }
                let TestResponse {
                    status,
                    headers,
                    body,
                } = routes.get(&path).cloned().unwrap_or(TestResponse {
                    status: 404,
                    headers: vec![],
                    body: b"not found".to_vec(),
                });
                let reason = match status {
                    200 => "OK",
                    302 => "Found",
                    _ => "Not Found",
                };
                let mut head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                head.push_str("\r\n");
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
                stream.flush().unwrap();
            }
        })
    }

    /// A client whose limits are short enough for a test to reach.
    fn quick_client(per_read: Duration, small_file: Duration) -> HttpClient {
        HttpClient::new(HttpTimeouts {
            resolve: Duration::from_secs(5),
            connect: Duration::from_secs(5),
            send_request: Duration::from_secs(5),
            recv_response: Duration::from_secs(5),
            per_read,
            small_file,
            download: Duration::from_secs(30),
        })
    }

    /// A server on its own thread that serves one request slowly. Dropping it lets the thread go
    /// wherever it waits, for a client that never came, in a pause or after the last part, and
    /// joins it, so a test whose client gave up early neither hangs nor waits out the pauses.
    struct SlowServer {
        base: String,
        addr: SocketAddr,
        release: Option<mpsc::Sender<()>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl Drop for SlowServer {
        fn drop(&mut self) {
            drop(self.release.take());
            // Wakes the thread if it still waits for a client, which it then sends away.
            let _ = TcpStream::connect(self.addr);
            if let Some(handle) = self.handle.take()
                && handle.join().is_err()
                && !thread::panicking()
            {
                panic!("the slow server's thread panicked");
            }
        }
    }

    /// Serves one request: a `200` saying the body is `content_length` bytes, then each part of
    /// the body after its pause. The connection stays open after the last part until the server
    /// is dropped, so the client only sees the end of the body it was promised by timing out.
    fn start_slow_server(content_length: usize, parts: Vec<(Duration, Vec<u8>)>) -> SlowServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (release, released) = mpsc::channel::<()>();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            if let Err(mpsc::TryRecvError::Disconnected) = released.try_recv() {
                return;
            }
            // A test timing the response body can open the connection first with HEAD.
            // The client may give up and close the connection even mid-request.
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let mut warmup = false;
            loop {
                line.clear();
                if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
                    return;
                }
                warmup |= line.starts_with("HEAD ");
                if line.trim().is_empty() {
                    if !warmup {
                        break;
                    }
                    if stream
                        .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                        .is_err()
                    {
                        return;
                    }
                    warmup = false;
                }
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {content_length}\r\nConnection: close\r\n\r\n"
            );
            let mut send = |bytes: &[u8]| stream.write_all(bytes).and_then(|()| stream.flush());
            if send(head.as_bytes()).is_err() {
                return;
            }
            for (pause, bytes) in parts {
                if let Err(mpsc::RecvTimeoutError::Disconnected) = released.recv_timeout(pause) {
                    return;
                }
                if send(&bytes).is_err() {
                    return;
                }
            }
            let _ = released.recv();
        });
        SlowServer {
            base: format!("http://{addr}"),
            addr,
            release: Some(release),
            handle: Some(handle),
        }
    }

    fn update_at(url: String, payload_sha256: String, size: u64) -> AvailableUpdate {
        AvailableUpdate {
            version: "0.2.0".to_owned(),
            notes: None,
            url,
            sha256: Some(payload_sha256),
            size: Some(size),
            can_install: true,
            install_blocked_reason: None,
        }
    }

    #[test]
    fn the_shipped_client_bounds_every_part_of_a_request() {
        let config = http_client().agent.config();
        let timeouts = config.timeouts();
        assert_eq!(timeouts.resolve, Some(HTTP_TIMEOUTS.resolve));
        assert_eq!(timeouts.connect, Some(HTTP_TIMEOUTS.connect));
        assert_eq!(timeouts.send_request, Some(HTTP_TIMEOUTS.send_request));
        assert_eq!(timeouts.recv_response, Some(HTTP_TIMEOUTS.recv_response));
        assert_eq!(config.timeout_per_read(), Some(HTTP_TIMEOUTS.per_read));
        // The agent's own limit is the download's, so it never cuts off a slow archive download.
        assert_eq!(timeouts.global, Some(HTTP_TIMEOUTS.download));
        assert!(HTTP_TIMEOUTS.small_file < HTTP_TIMEOUTS.download);
        assert!(HTTP_TIMEOUTS.per_read < HTTP_TIMEOUTS.small_file);
    }

    #[test]
    fn a_download_reports_progress_at_once_then_at_most_every_throttle() {
        let start = Instant::now();
        assert!(progress_due(None, start));
        assert!(!progress_due(Some(start), start));
        assert!(!progress_due(
            Some(start),
            start + PROGRESS_THROTTLE - Duration::from_nanos(1)
        ));
        assert!(progress_due(Some(start), start + PROGRESS_THROTTLE));
        // A clock that reads earlier than the last report is not due, rather than a panic.
        assert!(!progress_due(Some(start + PROGRESS_THROTTLE), start));
    }

    #[test]
    fn each_hop_of_a_fetch_gets_only_what_is_left_of_its_time_limit() {
        let start = Instant::now();
        let limit = Duration::from_millis(300);
        let deadline = start + limit;
        assert_eq!(remaining_budget(deadline, start), Some(limit));
        // A redirect that took 200 ms leaves the file it leads to 100 ms.
        assert_eq!(
            remaining_budget(deadline, start + Duration::from_millis(200)),
            Some(Duration::from_millis(100))
        );
        assert_eq!(remaining_budget(deadline, deadline), None);
        assert_eq!(
            remaining_budget(deadline, deadline + Duration::from_millis(1)),
            None
        );
    }

    #[test]
    fn a_slow_server_lets_go_as_soon_as_it_is_dropped() {
        // Before any client came, as when a test's client gave up on an earlier hop.
        drop(start_slow_server(1, vec![]));

        // In the middle of a pause long enough to hang the test.
        let server = start_slow_server(
            2,
            vec![
                (Duration::ZERO, b" ".to_vec()),
                (Duration::from_secs(600), b" ".to_vec()),
            ],
        );
        let http = quick_client(Duration::from_secs(5), Duration::from_secs(5));
        let response = http_get_response(&http, &server.base, http.small_file_limit).unwrap();
        let mut reader = response.content.into_body().into_reader();
        let mut first = [0u8; 1];
        reader.read_exact(&mut first).unwrap();
        drop(server);
    }

    #[test]
    fn a_download_whose_body_stops_arriving_fails_and_removes_its_file() {
        let server = start_slow_server(1_000, vec![(Duration::ZERO, vec![7u8; 10])]);
        let http = quick_client(Duration::from_millis(200), Duration::from_secs(5));
        let update = update_at(
            format!("{}/Bruk.tar.gz", server.base),
            "0".repeat(64),
            1_000,
        );

        let tmp = TempDir::new().unwrap();
        let err = download_update_into(&http, &update, tmp.path(), |_, _| {}).unwrap_err();

        assert_eq!(err, "Download interrupted: the server stopped sending data");
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn an_update_check_whose_manifest_trickles_in_gives_up_at_its_time_limit() {
        // A byte every 50 ms never trips the per-read limit, so only the fetch's own limit ends it.
        let parts = (0..100)
            .map(|_| (Duration::from_millis(50), b" ".to_vec()))
            .collect();
        let server = start_slow_server(100, parts);
        // Reuse an open connection so a slow connect can't consume the body timeout.
        let http = quick_client(Duration::from_secs(4), Duration::from_secs(1));
        http.agent.head(&server.base).call().unwrap();
        let config = Config::parse(
            &serde_json::to_vec(&serde_json::json!({
                "id": "dev.frithuz.bruk",
                "version": "0.1.0",
                "url": format!("{}/releases/latest/download/latest.json", server.base),
                "publicKey": TEST_PUBLIC_KEY,
            }))
            .unwrap(),
        )
        .unwrap();

        let err = check_with_config(
            &http,
            &config,
            "macos-aarch64",
            None,
            Path::new("/Applications/Bruk.app/Contents/MacOS/Bruk"),
        )
        .unwrap_err();

        assert_eq!(
            err,
            "Could not check for updates: Failed reading response body: the server took too long to send it"
        );
    }

    #[test]
    fn the_time_limit_of_a_manifest_fetch_covers_its_redirects_together() {
        use std::cell::Cell;

        // Two redirects take 200 ms each. The first leaves 100 ms for the
        // second, and the client must never begin a third request.
        let now = Cell::new(Instant::now());
        let mut hops = Vec::new();
        let err = follow_redirects(
            "https://example.test/latest.json",
            Duration::from_millis(300),
            || now.get(),
            |url, remaining| {
                hops.push((url.to_owned(), remaining));
                now.set(now.get() + Duration::from_millis(200));
                Ok(ureq::http::Response::builder()
                    .status(302)
                    .header("Location", format!("/hop{}", hops.len()))
                    .body(())
                    .unwrap())
            },
        )
        .unwrap_err();
        assert_eq!(
            hops,
            [
                (
                    "https://example.test/latest.json".to_owned(),
                    Duration::from_millis(300)
                ),
                (
                    "https://example.test/hop1".to_owned(),
                    Duration::from_millis(100)
                ),
            ]
        );
        assert_eq!(
            err,
            "Network request failed: the server took too long to send it"
        );
    }

    #[test]
    fn an_archive_download_may_take_longer_than_a_manifest_fetch() {
        let payload = b"slow-but-healthy-archive".to_vec();
        // Three parts 30 ms apart: past the 50 ms a manifest gets, within each read's limit.
        let parts = payload
            .chunks(8)
            .map(|part| (Duration::from_millis(30), part.to_vec()))
            .collect();
        let server = start_slow_server(payload.len(), parts);
        let http = quick_client(Duration::from_secs(2), Duration::from_millis(50));
        let update = update_at(
            format!("{}/Bruk.tar.gz", server.base),
            nsh_updater::sha256(&payload),
            payload.len() as u64,
        );

        let tmp = TempDir::new().unwrap();
        let archive = download_update_into(&http, &update, tmp.path(), |_, _| {}).unwrap();

        assert_eq!(fs::read(&archive).unwrap(), payload);
    }

    #[test]
    fn resolves_shipped_config_path_inside_macos_app_bundle() {
        let exe = Path::new("/Applications/Bruk.app/Contents/MacOS/Bruk");
        let path = shipped_config_path_for_exe(exe).unwrap();
        assert_eq!(
            path,
            Path::new("/Applications/Bruk.app/Contents/Resources/nsh/assets/nsh-updater.json")
        );

        let dev_exe = Path::new("/Users/dev/project/target/debug/factory-app");
        assert!(shipped_config_path_for_exe(dev_exe).is_none());
    }

    /// `latest.json` offering `version` at `archive_url` for `macos-aarch64`, and its signature.
    fn signed_manifest(version: &str, archive_url: &str, payload: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let manifest = serde_json::to_vec(&serde_json::json!({
            "id": "dev.frithuz.bruk",
            "version": version,
            "notes": "Auto-updater support",
            "platforms": {
                "macos-aarch64": {
                    "url": archive_url,
                    "sha256": nsh_updater::sha256(payload),
                    "size": payload.len() as u64,
                }
            }
        }))
        .unwrap();
        let signature = nsh_updater::sign(TEST_SECRET_KEY, &manifest)
            .unwrap()
            .into_bytes();
        (manifest, signature)
    }

    fn ok(body: Vec<u8>) -> TestResponse {
        TestResponse {
            status: 200,
            headers: vec![],
            body,
        }
    }

    fn redirect(location: &str) -> TestResponse {
        TestResponse {
            status: 302,
            headers: vec![("Location".to_owned(), location.to_owned())],
            body: vec![],
        }
    }

    #[test]
    fn check_and_download_take_every_file_from_the_release_the_manifest_comes_from() {
        let (listener, base) = bind_test_server();
        let payload = b"fake-tar-gz-archive-payload-for-bruk-0.2.0".to_vec();
        // The archive's URL names its release, as `nsh update-manifest --base-url` writes it.
        let release = format!("{base}/releases/download/v0.2.0");
        let (manifest, signature) = signed_manifest(
            "0.2.0",
            &format!("{release}/Bruk-0.2.0-macos-aarch64.tar.gz"),
            &payload,
        );
        let (_, newer_signature) = signed_manifest(
            "0.3.0",
            &format!("{base}/releases/download/v0.3.0/Bruk-0.3.0-macos-aarch64.tar.gz"),
            b"newer",
        );
        // As on GitHub, `releases/latest` leads to the newest release's tag and that to storage
        // that doesn't name the file. v0.3.0 comes out once the manifest has been read, so by then
        // `releases/latest` leads to its signature.
        let routes = HashMap::from([
            (
                "/releases/latest/download/latest.json".to_owned(),
                redirect("/releases/download/v0.2.0/latest.json"),
            ),
            (
                "/releases/download/v0.2.0/latest.json".to_owned(),
                redirect("/storage/7f3a?sig=abc"),
            ),
            ("/storage/7f3a?sig=abc".to_owned(), ok(manifest)),
            (
                "/releases/download/v0.2.0/latest.json.sig".to_owned(),
                ok(signature),
            ),
            (
                "/releases/download/v0.2.0/Bruk-0.2.0-macos-aarch64.tar.gz".to_owned(),
                ok(payload.clone()),
            ),
            (
                "/releases/latest/download/latest.json.sig".to_owned(),
                redirect("/releases/download/v0.3.0/latest.json.sig"),
            ),
            (
                "/releases/download/v0.3.0/latest.json.sig".to_owned(),
                ok(newer_signature),
            ),
        ]);
        let server = serve_test_routes(listener, routes, 5);

        let config_json = serde_json::to_vec(&serde_json::json!({
            "id": "dev.frithuz.bruk",
            "version": "0.1.0",
            "url": format!("{base}/releases/latest/download/latest.json"),
            "publicKey": TEST_PUBLIC_KEY,
        }))
        .unwrap();
        let config = Config::parse(&config_json).unwrap();

        let outcome = check_with_config(
            http_client(),
            &config,
            "macos-aarch64",
            None,
            Path::new("/Applications/Bruk.app/Contents/MacOS/Bruk"),
        )
        .unwrap();

        let CheckOutcome::Available(update) = outcome else {
            panic!("expected Available, got {outcome:?}");
        };
        assert_eq!(update.version, "0.2.0");
        assert_eq!(update.notes.as_deref(), Some("Auto-updater support"));
        assert_eq!(
            update.url,
            format!("{release}/Bruk-0.2.0-macos-aarch64.tar.gz")
        );

        let tmp = TempDir::new().unwrap();
        let mut last_progress = (0u64, None);
        let archive =
            download_update_into(http_client(), &update, tmp.path(), |received, total| {
                last_progress = (received, total);
            })
            .unwrap();

        assert_eq!(fs::read(&archive).unwrap(), payload);
        assert_eq!(
            last_progress,
            (payload.len() as u64, Some(payload.len() as u64))
        );
        server.join().unwrap();
    }

    #[test]
    fn the_signature_is_next_to_the_last_url_that_names_the_manifest() {
        let config = Config::parse(&shipped_config_json("0.1.0", true)).unwrap();
        let latest = "https://github.com/frithuz/Bruk/releases/latest/download/latest.json";
        let tagged = "https://github.com/frithuz/Bruk/releases/download/v0.2.0/latest.json";
        let storage =
            "https://release-assets.githubusercontent.com/1/5f1c?rscd=filename%3Dlatest.json";
        let urls = |list: &[&str]| list.iter().map(|url| (*url).to_owned()).collect::<Vec<_>>();

        assert_eq!(
            signature_url(&config, &urls(&[latest, tagged, storage])).as_deref(),
            Some("https://github.com/frithuz/Bruk/releases/download/v0.2.0/latest.json.sig")
        );
        // Without a redirect it's next to the manifest asked for, as `Config::signature_url` is.
        assert_eq!(
            signature_url(&config, &urls(&[latest])),
            config.signature_url()
        );
        assert_eq!(signature_url(&config, &urls(&[])), config.signature_url());

        let unkeyed = Config::parse(&shipped_config_json("0.1.0", false)).unwrap();
        assert_eq!(signature_url(&unkeyed, &urls(&[latest, tagged])), None);
    }

    #[test]
    fn a_file_name_is_the_last_segment_of_the_path() {
        assert_eq!(
            file_name("https://example.com/releases/download/v1.0.0/latest.json"),
            "latest.json"
        );
        assert_eq!(
            file_name("https://example.com/bruk/latest.json?channel=stable#top"),
            "latest.json"
        );
        assert_eq!(
            file_name("https://example.com/storage/5f1c?filename=latest.json"),
            "5f1c"
        );
        assert_eq!(file_name("https://example.com/"), "");
    }

    #[test]
    fn download_rejects_corrupted_sha256_and_cleans_up_file() {
        let mut routes = HashMap::new();
        routes.insert(
            "/bad.tar.gz".to_owned(),
            TestResponse {
                status: 200,
                headers: vec![],
                body: b"tampered bytes".to_vec(),
            },
        );
        let (base, server) = start_test_server(routes, 1);

        let update = AvailableUpdate {
            version: "0.2.0".to_owned(),
            notes: None,
            url: format!("{base}/bad.tar.gz"),
            sha256: Some("0".repeat(64)),
            size: Some(14),
            can_install: true,
            install_blocked_reason: None,
        };

        let tmp = TempDir::new().unwrap();
        let err = download_update_into(http_client(), &update, tmp.path(), |_, _| {}).unwrap_err();
        assert!(err.contains("checksum"), "unexpected error: {err}");
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
        server.join().unwrap();
    }

    #[test]
    fn translocated_app_reports_move_to_applications_reason() {
        let mut available = Available::default();
        available.version = "0.2.0".to_owned();
        available.url = "https://github.com/frithuz/Bruk/releases/latest/download/Bruk-0.2.0-macos-aarch64.tar.gz".to_owned();
        available.sha256 = Some("a".repeat(64));

        let mapped = to_available_update(
            available,
            None,
            Path::new(
                "/private/var/folders/xx/AppTranslocation/1234/d/Bruk.app/Contents/MacOS/Bruk",
            ),
        );
        assert!(!mapped.can_install);
        assert!(
            mapped
                .install_blocked_reason
                .as_deref()
                .is_some_and(|msg| msg.contains("/Applications"))
        );
    }

    /// The manifest of a `github` release source is on `github.com`, the first of the hosts the
    /// Internet Access Policy has to name for the updater.
    #[test]
    fn a_github_release_source_checks_a_network_host() {
        let config = Config::parse(&shipped_config_json("0.2.0", true)).unwrap();
        let url = config.manifest_url();
        let host = url
            .strip_prefix("https://")
            .and_then(|rest| rest.split('/').next())
            .unwrap();
        assert_eq!(host, "github.com");
        assert!(NETWORK_HOSTS.contains(&host));
    }

    #[test]
    fn unstamped_bundles_are_dev_builds() {
        let config_for = |version: &str| {
            let json = serde_json::to_vec(&serde_json::json!({
                "id": "dev.frithuz.bruk",
                "version": version,
                "github": "frithuz/Bruk",
            }))
            .unwrap();
            Config::parse(&json).unwrap()
        };

        assert!(is_dev_build(&config_for("0.0.0")));
        assert!(!is_dev_build(&config_for("0.1.0")));
        assert!(!is_dev_build(&config_for("1.0.0")));
    }

    /// A shipped `nsh-updater.json` of version `version`, with `TEST_PUBLIC_KEY` when `keyed`.
    fn shipped_config_json(version: &str, keyed: bool) -> Vec<u8> {
        let mut json = serde_json::json!({
            "id": "dev.frithuz.bruk",
            "version": version,
            "github": "frithuz/Bruk",
        });
        if keyed {
            json["publicKey"] = TEST_PUBLIC_KEY.into();
        }
        serde_json::to_vec(&json).unwrap()
    }

    fn shipped_config(raw: Vec<u8>, exe: PathBuf) -> ShippedConfig {
        let config = Config::parse(&raw).unwrap();
        ShippedConfig { raw, config, exe }
    }

    #[test]
    fn a_release_without_a_public_key_does_not_check_for_updates() {
        let config_for = |version: &str, keyed: bool| {
            Config::parse(&shipped_config_json(version, keyed)).unwrap()
        };

        assert_eq!(
            why_updates_are_off(&config_for("0.2.0", false)),
            Some(NO_PUBLIC_KEY_REASON)
        );
        assert_eq!(why_updates_are_off(&config_for("0.2.0", true)), None);
        assert_eq!(
            why_updates_are_off(&config_for("0.0.0", false)),
            Some(DEV_BUILD_REASON)
        );
    }

    #[test]
    fn a_release_without_a_public_key_installs_no_update() {
        let tmp = TempDir::new().unwrap();
        let archive = tmp.path().join("update.tar.gz");
        fs::write(&archive, "archive").unwrap();
        let shipped = shipped_config(
            shipped_config_json("0.2.0", false),
            PathBuf::from("/Applications/Bruk.app/Contents/MacOS/Bruk"),
        );

        let mut swapped = false;
        let err = install_shipped_update(&shipped, &archive, || swapped = true).unwrap_err();
        assert_eq!(
            err,
            "Cannot install update: this build has no key to verify updates with."
        );
        assert!(!swapped);

        let err = stage_shipped_update(&shipped, "0.3.0".to_owned(), archive.clone()).unwrap_err();
        assert_eq!(
            err,
            "Cannot stage update: this build has no key to verify updates with."
        );
        assert_eq!(fs::read(&archive).unwrap(), b"archive");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_update_signed_by_someone_else_is_refused_now_and_at_quit() {
        use signer::test_apps::{bruk_app, tar_gz};

        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        let raw = shipped_config_json("0.1.0", true);
        let installed = bruk_app(&apps, &raw, "1", true);
        let shipped = shipped_config(raw.clone(), installed.join("Contents/MacOS/Bruk"));
        // Bruk's id and layout, but signed by someone else: ad hoc, as anyone can.
        let other = bruk_app(&tmp.path().join("build"), &raw, "2", true);
        let archive = tar_gz(&other, &tmp.path().join("update.tar.gz"));

        let mut swapped = false;
        let err = install_shipped_update(&shipped, &archive, || swapped = true).unwrap_err();
        assert!(
            err.starts_with(
                "Could not install update: it isn't signed by the developer who signed this copy"
            ),
            "{err}"
        );
        assert!(!swapped);

        let err = stage_shipped_update(&shipped, "0.2.0".to_owned(), archive.clone()).unwrap_err();
        assert!(
            err.starts_with(
                "Could not stage update for quit: it isn't signed by the developer who signed"
            ),
            "{err}"
        );

        // The installed app is as it was, with nothing staged beside it.
        let plist = fs::read_to_string(installed.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains("<string>1</string>"), "{plist}");
        let beside: Vec<_> = fs::read_dir(&apps)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(beside, ["Bruk.app"]);
        assert!(archive.is_file());
    }

    #[cfg(target_os = "macos")]
    fn inode(path: impl AsRef<Path>) -> u64 {
        use std::os::unix::fs::MetadataExt as _;
        fs::metadata(path).unwrap().ino()
    }

    #[cfg(target_os = "macos")]
    fn launch_signed(app: &Path) -> Vec<u8> {
        use std::process::Command;
        let signature = Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(app)
            .output()
            .unwrap();
        assert!(signature.status.success(), "{signature:?}");
        let output = Command::new(app.join("Contents/MacOS/Bruk"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn dev_cannot_touch_a_staged_release_or_update_itself() {
        use signer::test_apps::{app_with_channel, bruk_app, tar_gz};
        if updates_enabled() {
            return;
        }
        let tmp = TempDir::new().unwrap();
        let applications = tmp.path().join("Applications");
        let raw = shipped_config_json("0.1.0", true);
        let installed = bruk_app(&applications, &raw, "1", true);
        // A stray copy of the real updater config must not activate Dev updates.
        let dev = app_with_channel(&applications, &raw, "1", true, Channel::Dev, "dev");
        // Ad hoc signatures match by hash, so use inode changes to detect the replacement.
        let bundle = inode(&installed);
        let contents = installed.join("Contents");
        let original = inode(&contents);
        let original_dev = inode(dev.join("Contents/MacOS/Bruk"));
        let shipped = shipped_config(raw, installed.join("Contents/MacOS/Bruk"));
        let archive = tar_gz(&installed, &tmp.path().join("update.tar.gz"));
        stage_shipped_update(&shipped, "0.2.0".into(), archive.clone()).unwrap();

        let swapped = tar_gz(&dev, &tmp.path().join("swapped.tar.gz"));
        assert!(stage_shipped_update(&shipped, "0.3.0".into(), swapped.clone()).is_err());
        assert!(install_shipped_update(&shipped, &swapped, || panic!("unexpected swap")).is_err());
        assert_eq!(inode(&contents), original);
        assert_eq!(launch_signed(&dev), b"BRUK-CHANNEL:dev!\n");
        assert!(!has_packaged_updater_config());
        assert!(matches!(
            check_for_update(),
            Ok(CheckOutcome::Unavailable(_))
        ));
        assert!(updates_cache_dir().is_err());
        assert!(
            download_update(
                &update_at("http://127.0.0.1:1".into(), "a".repeat(64), 1),
                |_, _| panic!("attempted download")
            )
            .is_err()
        );
        assert!(stage_downloaded_update_for_quit("1.0.0".into(), archive.clone()).is_err());
        assert!(install_downloaded_update(&archive, || panic!("unexpected swap")).is_err());
        assert!(open_once_this_process_exits(&dev).is_err());
        clear_staged_update();
        assert_eq!(
            finish_staged_update_on_quit(|| panic!("unexpected swap")),
            None
        );
        assert!(archive.is_file());
        assert_eq!(inode(&contents), original);
        let mut swapped = false;
        assert_eq!(finish_pending_update(|| swapped = true), None);
        assert!(swapped);
        assert!(!archive.exists());
        assert_eq!(inode(dev.join("Contents/MacOS/Bruk")), original_dev);
        assert_eq!(inode(&installed), bundle);
        assert_ne!(inode(&contents), original);
        assert_eq!(launch_signed(&installed), b"BRUK-CHANNEL:release!\n");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn startup_requires_consistent_resources_and_identity_even_after_rename() {
        use signer::test_apps::bruk_app;
        let tmp = TempDir::new().unwrap();
        let app = bruk_app(tmp.path(), b"{}", "1", true);
        let renamed = tmp.path().join("Renamed.app");
        fs::rename(app, &renamed).unwrap();
        let exe = renamed.join("Contents/MacOS/Bruk");
        validate_identity(&exe, Channel::Release).unwrap();
        assert!(validate_identity(&exe, Channel::Dev).is_err());
        let resource = renamed.join("Contents/Resources/nsh/app.json");
        fs::write(
            &resource,
            r#"{"id":"dev.frithuz.bruk.dev","name":"Bruk Dev","version":"0.1.0"}"#,
        )
        .unwrap();
        assert!(validate_identity(&exe, Channel::Release).is_err());
        fs::remove_file(resource).unwrap();
        assert!(validate_identity(&exe, Channel::Release).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_immediate_update_swaps_contents_and_keeps_the_bundle_directory() {
        use signer::test_apps::{bruk_app, tar_gz};

        let tmp = TempDir::new().unwrap();
        let raw = shipped_config_json("0.1.0", true);
        let installed = bruk_app(&tmp.path().join("Applications"), &raw, "1", true);
        let shipped = shipped_config(raw, installed.join("Contents/MacOS/Bruk"));
        let bundle = inode(&installed);
        let contents = inode(installed.join("Contents"));
        // The app as it was signed: a release would be a newer build signed by the same team.
        let archive = tar_gz(&installed, &tmp.path().join("update.tar.gz"));

        let mut swapped = false;
        let renamed = install_shipped_update(&shipped, &archive, || swapped = true).unwrap();
        assert!(swapped);
        assert_eq!(renamed, None);
        assert_eq!(inode(&installed), bundle);
        assert_ne!(inode(installed.join("Contents")), contents);
        assert_eq!(launch_signed(&installed), b"BRUK-CHANNEL:release!\n");
        assert!(!archive.exists());
    }

    /// nsh-updater keeps the name an update gives the app, so a restart has to open the new one.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_update_that_renames_the_app_says_where_the_new_one_is() {
        use signer::test_apps::{bruk_app, tar_gz};

        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        let raw = shipped_config_json("0.1.0", true);
        let installed = bruk_app(&apps, &raw, "1", true);
        let shipped = shipped_config(raw, installed.join("Contents/MacOS/Bruk"));
        // The same signed app under another name: a bundle's name isn't part of its signature.
        let renamed_app = tmp.path().join("build").join("Bruk Next.app");
        fs::create_dir_all(renamed_app.parent().unwrap()).unwrap();
        fs::rename(
            bruk_app(&tmp.path().join("build"), &shipped.raw, "1", true),
            &renamed_app,
        )
        .unwrap();
        let archive = tar_gz(&renamed_app, &tmp.path().join("update.tar.gz"));

        let renamed = install_shipped_update(&shipped, &archive, || {}).unwrap();

        assert_eq!(renamed, Some(apps.join("Bruk Next.app")));
        assert_eq!(launch_signed(&renamed.unwrap()), b"BRUK-CHANNEL:release!\n");
        assert!(!installed.exists());
    }

    #[test]
    fn only_a_bundle_of_another_name_counts_as_renamed() {
        let old = Path::new("/Applications/Bruk.app/Contents/MacOS/Bruk");
        assert_eq!(renamed_bundle(old, old), None);
        // nsh's restart opens the bundle, whatever its executable is called.
        assert_eq!(
            renamed_bundle(
                old,
                Path::new("/Applications/Bruk.app/Contents/MacOS/BrukNext")
            ),
            None
        );
        assert_eq!(
            renamed_bundle(
                old,
                Path::new("/Applications/Bruk Next.app/Contents/MacOS/Bruk")
            ),
            Some(PathBuf::from("/Applications/Bruk Next.app"))
        );
    }

    #[test]
    fn the_renamed_app_starts_once_the_old_one_has_exited() {
        let tmp = TempDir::new().unwrap();
        let started = tmp.path().join("started app");
        // The old one, which runs until its input ends.
        let mut old = std::process::Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();

        let mut waiter =
            run_once_process_exits(old.id(), Path::new("/usr/bin/touch"), ["-a"], &started)
                .unwrap();
        assert!(waiter.try_wait().unwrap().is_none());
        assert!(!started.exists());

        drop(old.stdin.take());
        old.wait().unwrap();
        assert!(waiter.wait().unwrap().success());
        assert!(started.exists());
    }

    #[test]
    fn format_bytes_renders_readable_units() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(4_096), "4 KB");
        assert_eq!(format_bytes(12 * 1024 * 1024), "12.0 MB");
    }
}
