//! Installing a binary agent from the registry through the module test host, as an agent module
//! does: the first-launch preview, verified installs, updates side by side, pinning, rolling back,
//! pruning, and the archives it refuses.

mod support;

use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use factory_acp::{
    archive::UnpackLimits,
    install::{BinaryAgentInstaller, BinaryAgentSpec, DOWNLOADS_DIR, STATE_FILE, VERSIONS_DIR},
    registry::{REGISTRY_URL, RegistryClient},
};
use factory_module_api::{
    CancelToken, ModuleContext, ModuleError, NoProgress, ProgressReport,
    agent::{InstallRequest, InstallStatus},
    services::{Checksum, HttpError},
    testing::{HttpFixture, RecordingProgress, TestHost},
};
use support::{
    AGENT_ID, Entry, MAC, agent_archive, archive_url, binary_agent, file, registry, serve_registry,
    serve_version,
};

const ESTIMATED_SIZE: u64 = 200 * 1024 * 1024;

fn installer() -> BinaryAgentInstaller {
    installer_with(BinaryAgentSpec::new(AGENT_ID, "Test Agent"))
}

fn installer_with(spec: BinaryAgentSpec) -> BinaryAgentInstaller {
    BinaryAgentInstaller::new(
        spec.with_estimated_download_bytes(ESTIMATED_SIZE),
        Arc::new(RegistryClient::new()),
    )
}

fn install(
    installer: &BinaryAgentInstaller,
    ctx: &ModuleContext,
) -> Result<InstallStatus, ModuleError> {
    installer.install_or_update(
        ctx,
        InstallRequest::InstallOrUpdate,
        &NoProgress,
        &CancelToken::new(),
    )
}

fn versions_dir(host: &TestHost) -> std::path::PathBuf {
    host.storage().data_root().join(VERSIONS_DIR)
}

/// The version folders on disk, leaving out folders of installs under way.
fn versions_on_disk(host: &TestHost) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(versions_dir(host))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn installed(status: &InstallStatus) -> (&str, Option<&str>, Option<&str>, Option<&str>) {
    match status {
        InstallStatus::Installed {
            version,
            available_update,
            pinned_version,
            rollback_version,
            ..
        } => (
            version.as_str(),
            available_update.as_deref(),
            pinned_version.as_deref(),
            rollback_version.as_deref(),
        ),
        other => panic!("expected an installed agent, got {other:?}"),
    }
}

fn error(status: &InstallStatus) -> (&str, bool, Option<&str>) {
    match status {
        InstallStatus::Error {
            message,
            retryable,
            installed_version,
        } => (message.as_str(), *retryable, installed_version.as_deref()),
        other => panic!("expected an install error, got {other:?}"),
    }
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[test]
fn offers_a_download_preview_before_the_first_install() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    serve_version(&host, "1.0.0");

    let status = installer().status(&host.context());
    let InstallStatus::NotInstalled {
        download_preview: Some(preview),
    } = status
    else {
        panic!("expected a download preview, got {status:?}");
    };
    assert_eq!(preview.package_name, AGENT_ID);
    assert_eq!(preview.version, "1.0.0");
    assert_eq!(preview.source_url, archive_url("1.0.0", MAC));
    assert_eq!(preview.estimated_size_bytes, Some(ESTIMATED_SIZE));
    assert_eq!(preview.license_name.as_deref(), Some("proprietary"));
    assert_eq!(
        preview.license_url.as_deref(),
        Some("https://acme.example/terms")
    );
    // Nothing is downloaded until the install is asked for.
    assert!(host.http().downloads().is_empty());
}

#[test]
fn checks_sha512_release_archives_before_installing() {
    use sha2::{Digest, Sha512};
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let archive = serve_version(&host, "1.0.0");
    let mut entry = binary_agent("1.0.0", &[(MAC, &archive)]);
    let target = entry["distribution"]["binary"][MAC]
        .as_object_mut()
        .unwrap();
    target.remove("sha256");
    target.insert(
        "sha512".into(),
        format!("{:x}", Sha512::digest(&archive)).into(),
    );
    serve_registry(&host, &registry(vec![entry]));
    let installer = installer();
    install(&installer, &host.context()).unwrap();
    assert!(
        matches!(host.http().downloads()[0].checksum, Some(Checksum::Sri(ref sri)) if sri.starts_with("sha512-"))
    );
}

#[test]
fn installs_the_archive_for_this_mac_whole_into_its_version_folder() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let archive = serve_version(&host, "1.0.0");
    let installer = installer();
    let progress = RecordingProgress::new();

    let status = installer
        .install_or_update(
            &ctx,
            InstallRequest::InstallOrUpdate,
            &progress,
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(installed(&status), ("1.0.0", None, None, None));
    let InstallStatus::Installed { detail, .. } = &status else {
        unreachable!()
    };
    assert_eq!(detail.as_deref(), Some("From the ACP Registry"));

    // The download went through the host, checked against the registry's SHA-256.
    let downloads = host.http().downloads();
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].url, archive_url("1.0.0", MAC));
    assert_eq!(
        downloads[0].checksum,
        Some(Checksum::Sha256Hex(support::sha256_hex(&archive)))
    );
    assert!(
        downloads[0]
            .destination
            .starts_with(host.storage().cache_root().join(DOWNLOADS_DIR))
    );
    assert_eq!(downloads[0].max_bytes, Some(1024 * 1024 * 1024));
    // ... and is removed once unpacked.
    assert!(!downloads[0].destination.exists());

    // Everything in the archive is unpacked together.
    let version_dir = versions_dir(&host).join("1.0.0");
    assert!(version_dir.join("test-agent-acp").is_file());
    assert!(version_dir.join("test-agent").is_file());
    assert_eq!(
        fs::read_to_string(version_dir.join("lib/data.txt")).unwrap(),
        "data"
    );
    #[cfg(unix)]
    {
        assert_eq!(mode(&version_dir.join("test-agent-acp")), 0o755);
        assert_eq!(mode(&version_dir.join("lib/data.txt")), 0o644);
    }
    assert!(host.storage().data_root().join(STATE_FILE).is_file());
    assert_eq!(versions_on_disk(&host), ["1.0.0"]);

    let phases: Vec<String> = progress.reports().into_iter().map(|r| r.phase).collect();
    for phase in [
        "Checking the ACP Registry",
        "Downloading Test Agent 1.0.0",
        "Verifying Test Agent 1.0.0",
        "Unpacking Test Agent 1.0.0",
        "Installed Test Agent 1.0.0",
    ] {
        assert!(phases.iter().any(|p| p == phase), "{phase} in {phases:?}");
    }

    // Sessions start the registry's command, with its arguments and variables.
    let launch = installer.launch(&ctx).unwrap();
    assert_eq!(launch.version, "1.0.0");
    assert_eq!(launch.program, version_dir.join("test-agent-acp"));
    assert_eq!(launch.install_dir, version_dir);
    let spec = launch.process_spec();
    assert_eq!(spec.program, version_dir.join("test-agent-acp"));
    assert_eq!(spec.args, ["--acp"]);
    assert_eq!(
        spec.env.get("TEST_AGENT_AUTO_UPDATE").map(String::as_str),
        Some("0")
    );
}

#[test]
fn a_download_that_does_not_match_the_registry_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    serve_version(&host, "1.0.0");
    let installer = installer();

    // The host's own check fails.
    host.http().fail_checksum(archive_url("1.0.0", MAC));
    let err = install(&installer, &ctx).unwrap_err();
    assert!(
        err.to_string().contains("doesn't match its checksum"),
        "{err}"
    );
    let status = installer.status(&ctx);
    let (message, retryable, usable) = error(&status);
    assert!(
        message.starts_with("couldn't download Test Agent 1.0.0"),
        "{message}"
    );
    assert!(retryable);
    assert_eq!(usable, None);
    assert!(versions_on_disk(&host).is_empty());

    // The bytes that arrive aren't the ones the registry describes, though the host let them
    // through: Bruk's own check catches them before anything is unpacked.
    let host_without_check = support::host(dir.path());
    serve_version(&host_without_check, "1.0.0");
    host_without_check.http().respond(
        archive_url("1.0.0", MAC),
        HttpFixture::ok(support::zip(&[file("test-agent-acp", "tampered", 0o755)])),
    );
    let err = install(&installer, &host_without_check.context()).unwrap_err();
    assert!(
        err.to_string()
            .contains("doesn't match the ACP Registry's SHA-256"),
        "{err}"
    );
    assert!(versions_on_disk(&host_without_check).is_empty());
    let leftovers: Vec<_> = fs::read_dir(host.storage().cache_root().join(DOWNLOADS_DIR))
        .unwrap()
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn entries_without_a_checksum_or_a_build_for_this_mac_are_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();

    let archive = agent_archive("1.0.0");
    let mut entry = binary_agent("1.0.0", &[(MAC, &archive)]);
    entry["distribution"]["binary"][MAC]
        .as_object_mut()
        .unwrap()
        .remove("sha256");
    serve_registry(&host, &registry(vec![entry]));
    let installer = installer();
    let status = installer.status(&ctx);
    let (message, retryable, _) = error(&status);
    assert!(message.contains("no SHA-256"), "{message}");
    assert!(!retryable);
    assert!(install(&installer, &ctx).is_err());
    assert!(host.http().downloads().is_empty());

    let fresh = support::host(tempfile::tempdir().unwrap().path());
    serve_registry(
        &fresh,
        &registry(vec![binary_agent("1.0.0", &[("linux-x86_64", &archive)])]),
    );
    let status = self::installer().status(&fresh.context());
    let (message, retryable, _) = error(&status);
    assert_eq!(message, "Test Agent isn't available for darwin-aarch64");
    assert!(!retryable);

    let unlisted = support::host(tempfile::tempdir().unwrap().path());
    serve_registry(&unlisted, &registry(Vec::new()));
    let status = self::installer().status(&unlisted.context());
    let (message, _, _) = error(&status);
    assert_eq!(message, "the ACP Registry doesn't list `test-acp`");
}

#[test]
fn an_unreachable_registry_shows_the_agent_as_unavailable_with_retry() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    host.http().fail(
        REGISTRY_URL,
        HttpError::Network {
            url: REGISTRY_URL.to_owned(),
            message: "offline".to_owned(),
        },
    );
    let status = installer().status(&host.context());
    let (message, retryable, usable) = error(&status);
    assert!(
        message.contains("couldn't reach the ACP Registry"),
        "{message}"
    );
    assert!(retryable);
    assert_eq!(usable, None);
}

#[test]
fn updates_install_beside_the_current_version_and_prune_older_ones() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let installer = installer();
    serve_version(&host, "1.0.0");
    install(&installer, &ctx).unwrap();

    // The registry moves on: the status says so once it has a newer copy.
    serve_version(&host, "1.1.0");
    let checked = installer
        .install_or_update(
            &ctx,
            InstallRequest::CheckForUpdate,
            &NoProgress,
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(installed(&checked), ("1.0.0", Some("1.1.0"), None, None));
    assert_eq!(host.http().downloads().len(), 1, "checking doesn't install");

    let updated = install(&installer, &ctx).unwrap();
    assert_eq!(installed(&updated), ("1.1.0", None, None, Some("1.0.0")));
    assert_eq!(versions_on_disk(&host), ["1.0.0", "1.1.0"]);
    assert_eq!(installer.launch(&ctx).unwrap().version, "1.1.0");

    serve_version(&host, "1.2.0");
    let updated = install(&installer, &ctx).unwrap();
    assert_eq!(installed(&updated), ("1.2.0", None, None, Some("1.1.0")));
    assert_eq!(versions_on_disk(&host), ["1.1.0", "1.2.0"]);

    // Already up to date: nothing to download.
    install(&installer, &ctx).unwrap();
    assert_eq!(host.http().downloads().len(), 3);
}

#[test]
fn a_running_session_keeps_its_version_until_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let installer = installer();
    serve_version(&host, "1.0.0");
    install(&installer, &ctx).unwrap();
    let session = installer.launch(&ctx).unwrap();

    serve_version(&host, "1.1.0");
    install(&installer, &ctx).unwrap();
    serve_version(&host, "1.2.0");
    install(&installer, &ctx).unwrap();
    // 1.0.0 is neither current nor previous, but a session still runs it.
    assert_eq!(versions_on_disk(&host), ["1.0.0", "1.1.0", "1.2.0"]);
    assert!(session.program.is_file());
    // The next session starts the new version.
    assert_eq!(installer.launch(&ctx).unwrap().version, "1.2.0");

    drop(session);
    installer.store().prune(&ctx).unwrap();
    assert_eq!(versions_on_disk(&host), ["1.1.0", "1.2.0"]);
}

#[test]
fn rolling_back_pins_the_earlier_version_until_unpinned() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let installer = installer();
    assert!(installer.rollback_version(&ctx).is_err());
    serve_version(&host, "1.0.0");
    install(&installer, &ctx).unwrap();
    let err = installer.rollback_version(&ctx).unwrap_err();
    assert_eq!(
        err.to_string(),
        "there's no earlier version of Test Agent to roll back to"
    );
    serve_version(&host, "1.1.0");
    install(&installer, &ctx).unwrap();

    let rolled_back = installer.rollback_version(&ctx).unwrap();
    assert_eq!(
        installed(&rolled_back),
        ("1.0.0", Some("1.1.0"), Some("1.0.0"), Some("1.1.0"))
    );
    assert_eq!(installer.launch(&ctx).unwrap().version, "1.0.0");

    // Updates leave a pinned agent where it is.
    let downloads = host.http().downloads().len();
    let status = install(&installer, &ctx).unwrap();
    assert_eq!(installed(&status).0, "1.0.0");
    assert_eq!(host.http().downloads().len(), downloads);

    // Unpinned, the next update goes back to the latest, already on disk.
    let unpinned = installer.pin_version(&ctx, None).unwrap();
    assert_eq!(installed(&unpinned).2, None);
    let status = install(&installer, &ctx).unwrap();
    assert_eq!(installed(&status), ("1.1.0", None, None, Some("1.0.0")));
    assert_eq!(host.http().downloads().len(), downloads);
}

#[test]
fn pinning_takes_an_installed_version() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let installer = installer();
    serve_version(&host, "1.0.0");
    install(&installer, &ctx).unwrap();
    serve_version(&host, "1.1.0");
    install(&installer, &ctx).unwrap();

    let err = installer
        .pin_version(&ctx, Some("0.9.0".to_owned()))
        .unwrap_err();
    assert_eq!(err.to_string(), "Test Agent 0.9.0 isn't installed");

    let pinned = installer
        .pin_version(&ctx, Some("1.0.0".to_owned()))
        .unwrap();
    assert_eq!(
        installed(&pinned),
        ("1.0.0", Some("1.1.0"), Some("1.0.0"), Some("1.1.0"))
    );

    // A newer release doesn't move the pin, and isn't downloaded.
    serve_version(&host, "1.2.0");
    let downloads = host.http().downloads().len();
    assert_eq!(installed(&install(&installer, &ctx).unwrap()).0, "1.0.0");
    assert_eq!(host.http().downloads().len(), downloads);
}

#[test]
fn installing_a_version_takes_one_on_disk_or_the_registry_latest() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let installer = installer();
    let install_version = |version: &str| {
        installer.install_or_update(
            &ctx,
            InstallRequest::InstallVersion {
                version: version.to_owned(),
            },
            &NoProgress,
            &CancelToken::new(),
        )
    };
    serve_version(&host, "1.0.0");
    install_version("1.0.0").unwrap();
    serve_version(&host, "1.1.0");

    let err = install_version("0.9.0").unwrap_err();
    assert_eq!(
        err.to_string(),
        "the ACP Registry offers Test Agent 1.1.0, not 0.9.0"
    );
    assert_eq!(installed(&install_version("1.1.0").unwrap()).0, "1.1.0");
    // Going back to a version on disk needs no download.
    let downloads = host.http().downloads().len();
    let status = install_version("1.0.0").unwrap();
    assert_eq!(
        installed(&status),
        ("1.0.0", Some("1.1.0"), None, Some("1.1.0"))
    );
    assert_eq!(host.http().downloads().len(), downloads);

    // A pinned agent's pin follows the version asked for.
    installer
        .pin_version(&ctx, Some("1.0.0".to_owned()))
        .unwrap();
    let status = install_version("1.1.0").unwrap();
    assert_eq!(installed(&status).0, "1.1.0");
    assert_eq!(installed(&status).2, Some("1.1.0"));

    // To one that has to be downloaded too.
    serve_version(&host, "1.2.0");
    let status = install_version("1.2.0").unwrap();
    assert_eq!(
        installed(&status),
        ("1.2.0", None, Some("1.2.0"), Some("1.1.0"))
    );
}

#[test]
fn status_reports_progress_while_the_first_install_runs() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    serve_version(&host, "1.0.0");
    let installer = installer();
    let seen = Mutex::new(Vec::new());
    let watch = |report: ProgressReport| {
        if report.phase.starts_with("Downloading") {
            seen.lock().unwrap().push(installer.status(&ctx));
        }
    };

    installer
        .install_or_update(
            &ctx,
            InstallRequest::InstallOrUpdate,
            &watch,
            &CancelToken::new(),
        )
        .unwrap();
    let seen = seen.into_inner().unwrap();
    assert!(!seen.is_empty());
    let InstallStatus::Installing {
        target_version,
        progress: Some(progress),
    } = &seen[seen.len() - 1]
    else {
        panic!("expected an install under way, got {:?}", seen.last());
    };
    assert_eq!(target_version.as_deref(), Some("1.0.0"));
    assert_eq!(progress.phase, "Downloading Test Agent 1.0.0");
    assert_eq!(progress.fraction(), Some(1.0));
}

#[test]
fn a_failed_update_keeps_the_installed_version_usable() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let installer = installer();
    serve_version(&host, "1.0.0");
    install(&installer, &ctx).unwrap();

    serve_version(&host, "1.1.0");
    host.http().fail(
        archive_url("1.1.0", MAC),
        HttpError::TimedOut {
            url: archive_url("1.1.0", MAC),
        },
    );
    assert!(install(&installer, &ctx).is_err());
    let status = installer.status(&ctx);
    let (message, retryable, usable) = error(&status);
    assert!(message.contains("didn't answer in time"), "{message}");
    assert!(retryable);
    assert_eq!(usable, Some("1.0.0"));
    assert_eq!(status.usable_version(), Some("1.0.0"));
    assert_eq!(installer.launch(&ctx).unwrap().version, "1.0.0");

    // Retrying once the download works clears the error.
    serve_version(&host, "1.1.0");
    assert_eq!(installed(&install(&installer, &ctx).unwrap()).0, "1.1.0");
}

#[test]
fn a_failure_is_forgotten_once_the_registry_moves_on() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let installer = installer();
    serve_version(&host, "1.0.0");
    host.http().fail(
        archive_url("1.0.0", MAC),
        HttpError::Status {
            url: archive_url("1.0.0", MAC),
            status: 404,
        },
    );
    assert!(install(&installer, &ctx).is_err());
    let status = installer.status(&ctx);
    let (message, retryable, _) = error(&status);
    assert!(message.contains("HTTP 404"), "{message}");
    assert!(!retryable);

    // A new release replaces the broken one: the agent can be installed again.
    serve_version(&host, "1.1.0");
    installer
        .install_or_update(
            &ctx,
            InstallRequest::CheckForUpdate,
            &NoProgress,
            &CancelToken::new(),
        )
        .unwrap();
    assert!(matches!(
        installer.status(&ctx),
        InstallStatus::NotInstalled {
            download_preview: Some(_)
        }
    ));
}

#[test]
fn updates_install_in_the_background_while_the_current_version_stays_usable() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let installer = installer();
    serve_version(&host, "1.0.0");
    install(&installer, &ctx).unwrap();
    serve_version(&host, "1.1.0");

    let during = Mutex::new(None);
    let watch = |report: ProgressReport| {
        if report.phase.starts_with("Unpacking") {
            *during.lock().unwrap() = Some((installer.status(&ctx), installer.launch(&ctx)));
        }
    };
    installer
        .install_or_update(
            &ctx,
            InstallRequest::InstallOrUpdate,
            &watch,
            &CancelToken::new(),
        )
        .unwrap();
    let (status, launch) = during.into_inner().unwrap().unwrap();
    assert_eq!(installed(&status), ("1.0.0", Some("1.1.0"), None, None));
    let InstallStatus::Installed { detail, .. } = &status else {
        unreachable!()
    };
    assert_eq!(
        detail.as_deref(),
        Some("Installing Test Agent 1.1.0 in the background")
    );
    assert_eq!(launch.unwrap().version, "1.0.0");
}

#[test]
fn installed_agents_start_offline() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    serve_version(&host, "1.0.0");
    install(&installer(), &host.context()).unwrap();

    // Bruk starts again with no network and no cached registry.
    fs::remove_dir_all(host.storage().cache_root()).unwrap();
    let offline = support::host(dir.path());
    offline.http().fail(
        REGISTRY_URL,
        HttpError::Network {
            url: REGISTRY_URL.to_owned(),
            message: "offline".to_owned(),
        },
    );
    let installer = installer();
    let ctx = offline.context();
    assert_eq!(
        installed(&installer.status(&ctx)),
        ("1.0.0", None, None, None)
    );
    let launch = installer.launch(&ctx).unwrap();
    assert_eq!(launch.args, ["--acp"]);
    assert!(launch.program.is_file());
}

#[test]
fn launching_before_installing_says_it_is_not_installed() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let err = installer().launch(&host.context()).unwrap_err();
    assert_eq!(err.to_string(), "Test Agent isn't installed yet");
    assert!(matches!(
        err,
        factory_module_api::agent::AgentError::NotInstalled { .. }
    ));
}

#[test]
fn a_cancelled_install_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    serve_version(&host, "1.0.0");
    let installer = installer();
    let cancel = CancelToken::new();
    cancel.cancel();
    let err = installer
        .install_or_update(&ctx, InstallRequest::InstallOrUpdate, &NoProgress, &cancel)
        .unwrap_err();
    assert!(err.is_cancelled(), "{err}");
    // Cancelling isn't a failure: the preview is still offered.
    assert!(matches!(
        installer.status(&ctx),
        InstallStatus::NotInstalled {
            download_preview: Some(_)
        }
    ));
    assert!(versions_on_disk(&host).is_empty());
}

#[test]
fn a_verified_download_left_by_an_unfinished_install_is_used_again() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let archive = serve_version(&host, "1.0.0");
    let downloads = host.storage().cache_root().join(DOWNLOADS_DIR);
    fs::create_dir_all(&downloads).unwrap();
    fs::write(
        downloads.join("test-acp-1.0.0-darwin-aarch64.zip"),
        &archive,
    )
    .unwrap();

    install(&installer(), &ctx).unwrap();
    assert!(host.http().downloads().is_empty());
    assert!(versions_dir(&host).join("1.0.0/test-agent-acp").is_file());
}

#[test]
fn gzip_compressed_tar_archives_install_too() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let archive = support::tar_gz(&[
        Entry::Dir("bin/"),
        file("bin/real-agent", "#!/bin/sh\n", 0o755),
        Entry::Symlink("test-agent-acp", "bin/real-agent"),
        file("share/notes.txt", "notes", 0o644),
    ]);
    serve_registry(
        &host,
        &registry(vec![binary_agent("1.0.0", &[(MAC, &archive)])]),
    );
    host.http()
        .respond(archive_url("1.0.0", MAC), HttpFixture::ok(archive));

    let installer = installer();
    install(&installer, &host.context()).unwrap();
    let version_dir = versions_dir(&host).join("1.0.0");
    assert!(
        fs::symlink_metadata(version_dir.join("test-agent-acp"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(version_dir.join("share/notes.txt")).unwrap(),
        "notes"
    );
    assert!(installer.launch(&host.context()).unwrap().program.is_file());
}

#[test]
fn links_that_stay_inside_the_archive_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let archive = support::zip(&[
        file("test-agent-acp", "#!/bin/sh\n", 0o755),
        Entry::Dir("Versions/A/"),
        file("Versions/A/lib.dylib", "lib", 0o644),
        Entry::Symlink("Versions/Current", "A"),
        Entry::Symlink("bin/agent", "../test-agent-acp"),
    ]);
    serve_registry(
        &host,
        &registry(vec![binary_agent("1.0.0", &[(MAC, &archive)])]),
    );
    host.http()
        .respond(archive_url("1.0.0", MAC), HttpFixture::ok(archive));

    install(&installer(), &host.context()).unwrap();
    let version_dir = versions_dir(&host).join("1.0.0");
    assert_eq!(
        fs::read_to_string(version_dir.join("Versions/Current/lib.dylib")).unwrap(),
        "lib"
    );
    assert_eq!(
        fs::read_link(version_dir.join("bin/agent")).unwrap(),
        Path::new("../test-agent-acp")
    );
}

#[test]
fn archives_that_reach_outside_their_folder_are_refused() {
    let cases: Vec<(&str, Vec<Entry>)> = vec![
        ("climbs out", vec![file("../escaped", "x", 0o644)]),
        ("absolute", vec![file("/tmp/escaped", "x", 0o644)]),
        (
            "links out",
            vec![Entry::Symlink("lib", "../../../../escaped")],
        ),
        ("links absolute", vec![Entry::Symlink("lib", "/etc")]),
        (
            "links out through another link",
            vec![
                Entry::Dir("a/"),
                Entry::Symlink("a/up", ".."),
                Entry::Symlink("a/out", "up/.."),
            ],
        ),
    ];
    for (case, mut entries) in cases {
        let dir = tempfile::tempdir().unwrap();
        let host = support::host(dir.path());
        entries.push(file("test-agent-acp", "#!/bin/sh\n", 0o755));
        let archive = support::zip(&entries);
        serve_registry(
            &host,
            &registry(vec![binary_agent("1.0.0", &[(MAC, &archive)])]),
        );
        host.http()
            .respond(archive_url("1.0.0", MAC), HttpFixture::ok(archive));
        let installer = installer();

        let err = install(&installer, &host.context()).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("couldn't unpack Test Agent 1.0.0: its entry"),
            "{case}: {err}"
        );
        let (_, retryable, _) = error(&installer.status(&host.context()));
        assert!(!retryable, "{case}");
        assert!(versions_on_disk(&host).is_empty(), "{case}");
        assert!(!dir.path().join("modules/escaped").exists(), "{case}");
        assert!(!Path::new("/tmp/escaped").exists(), "{case}");
    }
}

#[test]
fn archives_that_unpack_too_large_or_lack_the_command_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    serve_version(&host, "1.0.0");
    let small = installer_with(
        BinaryAgentSpec::new(AGENT_ID, "Test Agent").with_unpack_limits(UnpackLimits::new(16, 100)),
    );
    let err = install(&small, &host.context()).unwrap_err();
    assert_eq!(
        err.to_string(),
        "couldn't unpack Test Agent 1.0.0: it unpacks to more than 16 bytes"
    );
    assert!(versions_on_disk(&host).is_empty());

    let archive = support::zip(&[file("something-else", "x", 0o755)]);
    serve_registry(
        &host,
        &registry(vec![binary_agent("1.0.0", &[(MAC, &archive)])]),
    );
    host.http()
        .respond(archive_url("1.0.0", MAC), HttpFixture::ok(archive));
    let err = install(&installer(), &host.context()).unwrap_err();
    assert_eq!(
        err.to_string(),
        "Test Agent 1.0.0's download has no `./test-agent-acp` to run"
    );
    assert!(versions_on_disk(&host).is_empty());

    let not_an_archive = b"#!/bin/sh\n".to_vec();
    serve_registry(
        &host,
        &registry(vec![binary_agent("1.0.0", &[(MAC, &not_an_archive)])]),
    );
    host.http()
        .respond(archive_url("1.0.0", MAC), HttpFixture::ok(not_an_archive));
    let err = install(&installer(), &host.context()).unwrap_err();
    assert!(err.to_string().contains("isn't a zip file"), "{err}");
}

#[test]
fn a_registry_version_that_is_not_a_folder_name_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let archive = agent_archive("1.0.0");
    let mut entry = binary_agent("1.0.0", &[(MAC, &archive)]);
    entry["version"] = serde_json::json!("../../1.0.0");
    serve_registry(&host, &registry(vec![entry]));
    let err = install(&installer(), &host.context()).unwrap_err();
    assert!(
        err.to_string()
            .starts_with("the ACP Registry's entry for Test Agent can't be used"),
        "{err}"
    );
    assert!(host.http().downloads().is_empty());
}
