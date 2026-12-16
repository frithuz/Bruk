//! Installing an agent the registry distributes only on npm, through the module test host, as the
//! Codex module does: the first-launch preview, pnpm installs with the user's Node.js and pnpm or
//! Bruk's copies, Node.js `engines`, releases just out, updates side by side and rolling back,
//! choosing a version, and starting the entry point with Node.js.

mod support;

use std::{fs, path::PathBuf, sync::Arc};

use factory_acp::{
    install::{
        NODE_DOWNLOAD_ESTIMATE_BYTES, NpmAgentInstaller, NpmAgentSpec,
        PNPM_DOWNLOAD_ESTIMATE_BYTES, RUNTIME_SECTION, STATE_FILE, VERSIONS_DIR, VERSIONS_SECTION,
    },
    registry::RegistryClient,
    toolchain::{NODE_USE_BRUKS_ACTION, Toolchain},
};
use factory_module_api::{
    CancelToken, ModuleContext, ModuleError, NoProgress,
    agent::{AgentError, InstallRequest, InstallStatus},
    settings::SettingsItem,
    testing::TestHost,
};
use serde_json::Value;
use support::{
    binary_agent,
    npm::{
        ADAPTER, BRUKS_NODE, CODEX, CODEX_ID, FakePnpm, PnpmBehaviour, fake_pnpm_install, host,
        serve_codex, serve_node, serve_pnpm, toolchain, user_node, user_pnpm,
    },
    registry, serve_registry,
};

const ESTIMATE: u64 = 160 * 1024 * 1024;
const OFFLINE: &str =
    "Error: ERR_PNPM_META_FETCH_FAIL\n  × request to the registry failed: ECONNRESET\n";
/// As pnpm 12.28 prints it.
const NOT_PUBLISHED: &str = "Error: ERR_PNPM_NO_MATCHING_VERSION\n\n  × installing dependencies\n  ╰─▶ Failed to resolve dependency tree: No matching version found for @agentclientprotocol/codex-acp@9.9.9 while fetching it from https://registry.npmjs.org/\n\n      Failed to resolve @agentclientprotocol/codex-acp@9.9.9\n  help: The latest release of @agentclientprotocol/codex-acp is \"2.16.1\".\n";
const ENTRY: &str = "node_modules/@agentclientprotocol/codex-acp/dist/index.js";

fn installer(toolchain: Arc<Toolchain>) -> NpmAgentInstaller {
    NpmAgentInstaller::new(
        NpmAgentSpec::new(CODEX_ID, "Codex")
            .with_estimated_download_bytes(ESTIMATE)
            .with_component("Codex", CODEX),
        Arc::new(RegistryClient::new()),
        toolchain,
    )
}

fn install(
    installer: &NpmAgentInstaller,
    ctx: &ModuleContext,
) -> Result<InstallStatus, ModuleError> {
    installer.install_or_update(
        ctx,
        InstallRequest::InstallOrUpdate,
        &NoProgress,
        &CancelToken::new(),
    )
}

fn install_version(
    installer: &NpmAgentInstaller,
    ctx: &ModuleContext,
    version: &str,
) -> Result<InstallStatus, ModuleError> {
    installer.install_or_update(
        ctx,
        InstallRequest::InstallVersion {
            version: version.to_owned(),
        },
        &NoProgress,
        &CancelToken::new(),
    )
}

/// The user's Node.js 22 and pnpm 12 on the login shell's PATH. Returns the real Node.js.
fn users_tools(host: &TestHost, dir: &std::path::Path, node: &str) -> (PathBuf, PathBuf) {
    let bin = dir.join("bin");
    host.process().set_login_shell_path([bin.clone()]);
    let node = user_node(host, &bin, dir, node);
    let pnpm = user_pnpm(host, &bin, dir, "12.21.0");
    (node, pnpm)
}

fn installs(codex: &'static str) -> PnpmBehaviour {
    PnpmBehaviour::Install {
        codex,
        min_node_major: 16,
    }
}

fn versions_dir(host: &TestHost) -> PathBuf {
    host.storage().data_root().join(VERSIONS_DIR)
}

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

fn state(host: &TestHost) -> Value {
    serde_json::from_slice(&fs::read(host.storage().data_root().join(STATE_FILE)).unwrap()).unwrap()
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

fn installed(status: &InstallStatus) -> (&str, Option<&str>, Option<&str>) {
    match status {
        InstallStatus::Installed {
            version,
            rollback_version,
            detail,
            ..
        } => (
            version.as_str(),
            rollback_version.as_deref(),
            detail.as_deref(),
        ),
        other => panic!("expected an installed agent, got {other:?}"),
    }
}

fn pinned(status: &InstallStatus) -> Option<&str> {
    match status {
        InstallStatus::Installed { pinned_version, .. } => pinned_version.as_deref(),
        other => panic!("expected an installed agent, got {other:?}"),
    }
}

fn update(status: &InstallStatus) -> Option<&str> {
    match status {
        InstallStatus::Installed {
            available_update, ..
        } => available_update.as_deref(),
        other => panic!("expected an installed agent, got {other:?}"),
    }
}

fn rows(
    installer: &NpmAgentInstaller,
    ctx: &ModuleContext,
    section: &str,
) -> Vec<(String, String)> {
    installer
        .settings_sections(ctx)
        .into_iter()
        .find(|candidate| candidate.id == section)
        .unwrap()
        .items
        .into_iter()
        .filter_map(|item| match item {
            SettingsItem::InfoRow(row) => Some((row.label, row.value)),
            SettingsItem::Notice(notice) => Some((notice.title, notice.body)),
            _ => None,
        })
        .collect()
}

#[test]
fn offers_a_preview_of_the_package_and_of_brukss_copies_when_theyre_needed() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    serve_codex(&host, "2.12.1");

    let status = installer(toolchain()).status(&host.context());
    let InstallStatus::NotInstalled {
        download_preview: Some(preview),
    } = status
    else {
        panic!("expected a download preview, got {status:?}");
    };
    assert_eq!(preview.package_name, ADAPTER);
    assert_eq!(preview.version, "2.12.1");
    assert_eq!(
        preview.source_url,
        "https://www.npmjs.com/package/@agentclientprotocol/codex-acp/v/2.12.1"
    );
    assert_eq!(preview.license_name.as_deref(), Some("Apache-2.0"));
    // Nothing of the user's was found, so Bruk's Node.js and pnpm come too.
    assert_eq!(
        preview.estimated_size_bytes,
        Some(ESTIMATE + NODE_DOWNLOAD_ESTIMATE_BYTES + PNPM_DOWNLOAD_ESTIMATE_BYTES)
    );
    assert!(host.http().downloads().is_empty());

    let dir = tempfile::tempdir().unwrap();
    let host = support::npm::host(dir.path());
    serve_codex(&host, "2.12.1");
    users_tools(&host, dir.path(), "22.11.0");
    let InstallStatus::NotInstalled {
        download_preview: Some(preview),
    } = installer(toolchain()).status(&host.context())
    else {
        panic!("expected a download preview");
    };
    assert_eq!(preview.estimated_size_bytes, Some(ESTIMATE));
}

#[test]
fn installs_with_the_users_node_and_pnpm_and_starts_the_entry_point_with_node() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    serve_codex(&host, "2.12.1");
    let (node, pnpm) = users_tools(&host, dir.path(), "22.11.0");
    let fake = fake_pnpm_install(&host, installs("0.172.0"));
    let installer = installer(toolchain());

    let status = install(&installer, &ctx).unwrap();
    let (version, rollback, detail) = installed(&status);
    assert_eq!((version, rollback), ("2.12.1", None));
    assert_eq!(
        detail,
        Some("From the ACP Registry, through npm. Runs on Node.js 22.11.0 (yours).")
    );
    // Nothing downloaded through Bruk: the user's tools did it all.
    assert!(host.http().downloads().is_empty());

    let runs = fake.runs();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(run.spec.program, pnpm);
    assert_eq!(run.spec.args, ["install", "--ignore-scripts"]);
    assert!(run.spec.removes_var("npm_config_registry"));
    assert!(run.spec.removes_var("PNPM_CONFIG_STORE_DIR"));
    assert!(!run.spec.removes_var("PNPM_CONFIG_HOME"));
    assert!(run.spec.env.contains_key("PNPM_CONFIG_HOME"));
    assert!(
        run.workspace.contains("nodeVersion: \"22.11.0\"\n"),
        "{}",
        run.workspace
    );
    assert!(run.workspace.contains("engineStrict: true\n"));
    assert!(run.workspace.contains("minimumReleaseAge: 0\n"));
    assert_eq!(run.manifest["dependencies"][ADAPTER], "2.12.1");
    assert_eq!(run.manifest["private"], true);

    // Installed beside nothing else, with its settings and lockfile kept.
    assert_eq!(versions_on_disk(&host), ["2.12.1"]);
    let folder = versions_dir(&host).join("2.12.1");
    for kept in [
        "package.json",
        "pnpm-workspace.yaml",
        "pnpm-lock.yaml",
        ENTRY,
    ] {
        assert!(folder.join(kept).is_file(), "{kept}");
    }
    let record = &state(&host)["versions"]["2.12.1"];
    assert_eq!(record["command"], ENTRY);
    assert_eq!(
        record["source"],
        "npm:@agentclientprotocol/codex-acp@2.12.1"
    );
    assert_eq!(record["checksum"], "sha512-adapter-2.12.1==");
    assert_eq!(record["components"][CODEX], "0.172.0");
    assert_eq!(record["node"]["version"], "22.11.0");
    assert_eq!(record["node"]["bruks_copy"], false);

    let launch = installer.launch(&ctx).unwrap();
    assert_eq!(launch.version, "2.12.1");
    assert_eq!(launch.program, node);
    assert_eq!(
        launch.args,
        [folder.join(ENTRY).display().to_string(), "--acp".to_owned()]
    );
    assert_eq!(launch.env["CODEX_ACP_TELEMETRY"], "0");
    assert_eq!(launch.install_dir, folder);
    assert!(launch.runtime_lease.is_none());
    let spec = launch.process_spec();
    assert_eq!(spec.program, node);
    assert_eq!(spec.args[0], folder.join(ENTRY).display().to_string());

    assert_eq!(
        rows(&installer, &ctx, VERSIONS_SECTION),
        [
            (
                "ACP adapter".to_owned(),
                "@agentclientprotocol/codex-acp 2.12.1".to_owned()
            ),
            ("Codex".to_owned(), "@openai/codex 0.172.0".to_owned()),
        ]
    );
    let runtime = rows(&installer, &ctx, RUNTIME_SECTION);
    assert_eq!(
        runtime[0],
        ("Node.js".to_owned(), "22.11.0 (yours)".to_owned())
    );
    assert_eq!(
        runtime[2],
        ("pnpm".to_owned(), "12.21.0 (yours)".to_owned())
    );
}

#[test]
fn falls_back_to_brukss_node_when_a_package_doesnt_accept_the_users() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    serve_codex(&host, "2.12.1");
    users_tools(&host, dir.path(), "22.11.0");
    serve_node(&host);
    let fake = fake_pnpm_install(
        &host,
        PnpmBehaviour::Install {
            codex: "0.172.0",
            min_node_major: 24,
        },
    );
    let installer = installer(toolchain());

    let status = install(&installer, &ctx).unwrap();
    assert_eq!(
        installed(&status).2,
        Some("From the ACP Registry, through npm. Runs on Node.js 26.13.1 (Bruk's copy).")
    );
    let runs = fake.runs();
    assert_eq!(runs.len(), 2);
    assert!(runs[0].workspace.contains("nodeVersion: \"22.11.0\""));
    assert!(
        runs[1]
            .workspace
            .contains(&format!("nodeVersion: \"{BRUKS_NODE}\""))
    );
    // The refused attempt left nothing behind.
    assert_eq!(versions_on_disk(&host), ["2.12.1"]);

    let record = &state(&host)["versions"]["2.12.1"]["node"];
    assert_eq!(record["version"], BRUKS_NODE);
    assert_eq!(record["bruks_copy"], true);
    assert_eq!(record["refused_version"], "22.11.0");
    assert!(record["refused_reason"].as_str().unwrap().starts_with(
        "Unsupported engine for @agentclientprotocol/codex-acp@2.12.1: wanted: {\"node\":\">=24\"}"
    ));

    let launch = installer.launch(&ctx).unwrap();
    assert!(
        launch
            .program
            .ends_with("node-v26.13.1-darwin-arm64/bin/node")
    );
    assert!(launch.runtime_lease.is_some());

    let runtime = rows(&installer, &ctx, RUNTIME_SECTION);
    assert_eq!(
        runtime[0],
        ("Node.js".to_owned(), "26.13.1 (Bruk's copy)".to_owned())
    );
    let (title, note) = &runtime[2];
    assert_eq!(title, "Using Bruk's copy of Node.js");
    assert!(
        note.starts_with(
            "The installed version doesn't accept your Node.js 22.11.0 (Unsupported engine"
        ),
        "{note}"
    );
    assert!(
        note.ends_with("so it runs on Bruk's copy until the next update."),
        "{note}"
    );

    // "Use mine" can't move it: its engines refused the user's Node.js.
    installer
        .invoke_setting_action(&ctx, factory_acp::toolchain::NODE_USE_MINE_ACTION)
        .unwrap()
        .unwrap();
    assert!(installer.launch(&ctx).unwrap().runtime_lease.is_some());
}

#[test]
fn installs_and_updates_to_releases_that_have_only_just_come_out() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    serve_codex(&host, "2.12.1");
    users_tools(&host, dir.path(), "22.11.0");
    let fake = fake_pnpm_install(
        &host,
        PnpmBehaviour::Fresh {
            codex: "0.172.0",
            minutes_ago: 5,
        },
    );
    let installer = installer(toolchain());
    let status = install(&installer, &ctx).unwrap();
    assert_eq!(installed(&status).0, "2.12.1");

    serve_codex(&host, "2.13.0");
    fake.set(PnpmBehaviour::Fresh {
        codex: "0.173.0",
        minutes_ago: 0,
    });
    let status = install(&installer, &ctx).unwrap();
    assert_eq!(installed(&status).0, "2.13.0");
    assert_eq!((pinned(&status), update(&status)), (None, None));
}

#[test]
fn keeps_running_the_installed_version_when_an_update_fails() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    serve_codex(&host, "2.12.1");
    users_tools(&host, dir.path(), "22.11.0");
    let fake = fake_pnpm_install(&host, installs("0.172.0"));
    let installer = installer(toolchain());
    install(&installer, &ctx).unwrap();

    serve_codex(&host, "2.13.0");
    fake.set(PnpmBehaviour::Fail(OFFLINE));
    let err = install(&installer, &ctx).unwrap_err();
    assert!(err.to_string().contains("Codex 2.13.0"), "{err}");

    let status = installer.status(&ctx);
    let (message, retryable, usable) = error(&status);
    assert!(message.contains("2.13.0"));
    assert!(retryable);
    assert_eq!(usable, Some("2.12.1"));
    assert_eq!(installer.launch(&ctx).unwrap().version, "2.12.1");
    assert_eq!(versions_on_disk(&host), ["2.12.1"]);

    fake.set(installs("0.173.0"));
    let status = install(&installer, &ctx).unwrap();
    assert_eq!(installed(&status).0, "2.13.0");
}

#[test]
fn a_version_chosen_for_the_first_install_is_kept_until_unpinned() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    serve_codex(&host, "2.16.1");
    users_tools(&host, dir.path(), "22.11.0");
    let fake = fake_pnpm_install(&host, installs("0.172.0"));
    let installer = installer(toolchain());

    // As people might type it.
    let status = install_version(&installer, &ctx, " v2.12.1 ").unwrap();
    assert_eq!(installed(&status).0, "2.12.1");
    assert_eq!(pinned(&status), Some("2.12.1"));
    assert_eq!(update(&status), Some("2.16.1"));
    assert_eq!(
        fake.runs()[0].manifest["dependencies"][ADAPTER],
        "2.12.1",
        "pnpm is given the exact version"
    );
    assert_eq!(
        state(&host)["versions"]["2.12.1"]["source"],
        "npm:@agentclientprotocol/codex-acp@2.12.1"
    );
    assert_eq!(installer.launch(&ctx).unwrap().version, "2.12.1");

    // Updating leaves it there, until it's let update.
    let status = install(&installer, &ctx).unwrap();
    assert_eq!(installed(&status).0, "2.12.1");
    assert_eq!(fake.runs().len(), 1);
    let status = installer.pin_version(&ctx, None).unwrap();
    assert_eq!((installed(&status).0, pinned(&status)), ("2.12.1", None));
    fake.set(installs("0.178.0"));
    let status = install(&installer, &ctx).unwrap();
    assert_eq!((installed(&status).0, pinned(&status)), ("2.16.1", None));
}

#[test]
fn choosing_another_version_moves_the_pin() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    serve_codex(&host, "2.16.1");
    users_tools(&host, dir.path(), "22.11.0");
    let fake = fake_pnpm_install(&host, installs("0.178.0"));
    let installer = installer(toolchain());
    install(&installer, &ctx).unwrap();
    installer
        .pin_version(&ctx, Some("2.16.1".to_owned()))
        .unwrap();

    // Not installed yet, while another version is pinned.
    let status = install_version(&installer, &ctx, "2.12.1").unwrap();
    assert_eq!(
        (installed(&status).0, installed(&status).1, pinned(&status)),
        ("2.12.1", Some("2.16.1"), Some("2.12.1"))
    );
    assert_eq!(versions_on_disk(&host), ["2.12.1", "2.16.1"]);

    // One that's installed already needs no pnpm.
    let runs = fake.runs().len();
    let status = install_version(&installer, &ctx, "2.16.1").unwrap();
    assert_eq!(
        (installed(&status).0, installed(&status).1, pinned(&status)),
        ("2.16.1", Some("2.12.1"), Some("2.16.1"))
    );
    assert_eq!(fake.runs().len(), runs);

    // A pinned version whose folder has gone is installed again, though it isn't the latest.
    install_version(&installer, &ctx, "2.12.1").unwrap();
    fs::remove_dir_all(versions_dir(&host).join("2.12.1")).unwrap();
    let status = install(&installer, &ctx).unwrap();
    assert_eq!(
        (installed(&status).0, pinned(&status)),
        ("2.12.1", Some("2.12.1"))
    );
}

#[test]
fn a_version_that_cant_be_installed_leaves_the_current_one_and_its_pin() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    serve_codex(&host, "2.16.1");
    users_tools(&host, dir.path(), "22.11.0");
    let fake = fake_pnpm_install(&host, PnpmBehaviour::Fail(NOT_PUBLISHED));
    let installer = installer(toolchain());

    // Before the first install, it's still offered.
    let err = install_version(&installer, &ctx, "9.9.9").unwrap_err();
    assert!(
        err.to_string()
            .starts_with("pnpm couldn't install Codex 9.9.9: ")
            && err
                .to_string()
                .contains("No matching version found for @agentclientprotocol/codex-acp@9.9.9"),
        "{err}"
    );
    assert!(matches!(
        installer.status(&ctx),
        InstallStatus::NotInstalled { .. }
    ));

    fake.set(installs("0.172.0"));
    install_version(&installer, &ctx, "2.12.1").unwrap();
    let before = installer.status(&ctx);
    fake.set(PnpmBehaviour::Fail(NOT_PUBLISHED));
    install_version(&installer, &ctx, "9.9.9").unwrap_err();
    assert_eq!(installer.status(&ctx), before);

    // Anything npm would pick a version for is refused before pnpm runs.
    let runs = fake.runs().len();
    for inexact in [
        "",
        "latest",
        "2.12",
        "^2.12.1",
        "2.12.x",
        "2.12.1 || 2.16.1",
        "../2.12.1",
    ] {
        let err = install_version(&installer, &ctx, inexact).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "`{inexact}` isn't an exact version of Codex. Give the whole version, such as 1.2.3."
            )
        );
    }
    assert_eq!(fake.runs().len(), runs);
    assert_eq!(installer.status(&ctx), before);
    assert_eq!(versions_on_disk(&host), ["2.12.1"]);
    assert_eq!(installer.launch(&ctx).unwrap().version, "2.12.1");
}

#[test]
fn updates_install_beside_the_current_version_and_roll_back() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    serve_codex(&host, "2.12.1");
    users_tools(&host, dir.path(), "22.11.0");
    let fake = fake_pnpm_install(&host, installs("0.172.0"));
    let installer = installer(toolchain());
    install(&installer, &ctx).unwrap();

    serve_codex(&host, "2.13.0");
    let lease = installer.launch(&ctx).unwrap();
    fake.set(installs("0.173.0"));
    let status = install(&installer, &ctx).unwrap();
    assert_eq!(
        installed(&status),
        ("2.13.0", Some("2.12.1"), installed(&status).2)
    );
    assert_eq!(versions_on_disk(&host), ["2.12.1", "2.13.0"]);
    assert_eq!(
        state(&host)["versions"]["2.13.0"]["components"][CODEX],
        "0.173.0"
    );
    drop(lease);

    let status = installer.rollback_version(&ctx).unwrap();
    let InstallStatus::Installed {
        version,
        pinned_version,
        ..
    } = &status
    else {
        panic!("{status:?}");
    };
    assert_eq!(
        (version.as_str(), pinned_version.as_deref()),
        ("2.12.1", Some("2.12.1"))
    );
    assert_eq!(installer.launch(&ctx).unwrap().version, "2.12.1");
    assert_eq!(
        rows(&installer, &ctx, VERSIONS_SECTION)[1],
        ("Codex".to_owned(), "@openai/codex 0.172.0".to_owned())
    );
}

#[test]
fn without_a_usable_node_it_asks_to_be_installed_again_and_that_gets_brukss() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    serve_codex(&host, "2.12.1");
    let (node, _) = users_tools(&host, dir.path(), "22.11.0");
    fake_pnpm_install(&host, installs("0.172.0"));
    let installer = installer(toolchain());
    install(&installer, &ctx).unwrap();

    // The user removed their Node.js.
    fs::remove_file(&node).unwrap();
    let status = installer.status(&ctx);
    let (message, retryable, usable) = error(&status);
    assert_eq!(
        message,
        "Codex needs Node.js 22 or later, and Bruk's copy isn't downloaded yet. Install Codex again to download it."
    );
    assert!(retryable);
    assert_eq!(usable, None);
    let err = installer.launch(&ctx).unwrap_err();
    assert!(matches!(err, AgentError::NotInstalled { .. }), "{err:?}");

    serve_node(&host);
    let status = install(&installer, &ctx).unwrap();
    assert_eq!(
        installed(&status).2,
        Some("From the ACP Registry, through npm. Runs on Node.js 26.13.1 (Bruk's copy).")
    );
    assert!(
        installer
            .launch(&ctx)
            .unwrap()
            .program
            .ends_with("bin/node")
    );
}

#[test]
fn choosing_brukss_copy_installs_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    serve_codex(&host, "2.12.1");
    let (users_node, _) = users_tools(&host, dir.path(), "22.11.0");
    serve_node(&host);
    serve_pnpm(&host);
    let fake = fake_pnpm_install(&host, installs("0.172.0"));
    let installer = installer(toolchain());
    installer
        .invoke_setting_action(&ctx, NODE_USE_BRUKS_ACTION)
        .unwrap()
        .unwrap();
    installer
        .invoke_setting_action(&ctx, factory_acp::toolchain::PNPM_USE_BRUKS_ACTION)
        .unwrap()
        .unwrap();

    install(&installer, &ctx).unwrap();
    let run = &fake.runs()[0];
    assert!(
        run.spec
            .program
            .ends_with("runtimes/pnpm/versions/12.24.0/package/pnpm")
    );
    assert!(
        run.workspace
            .contains(&format!("nodeVersion: \"{BRUKS_NODE}\""))
    );
    assert_eq!(
        state(&host)["versions"]["2.12.1"]["node"]["bruks_copy"],
        true
    );
    assert!(installer.launch(&ctx).unwrap().runtime_lease.is_some());

    // Nothing refused the user's Node.js, so "Use mine" moves the installed version onto it.
    installer
        .invoke_setting_action(&ctx, factory_acp::toolchain::NODE_USE_MINE_ACTION)
        .unwrap()
        .unwrap();
    let launch = installer.launch(&ctx).unwrap();
    assert_eq!(launch.program, users_node);
    assert!(launch.runtime_lease.is_none());
}

#[test]
fn entries_without_an_npm_package_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let mut entry = binary_agent("1.0.0", &[]);
    entry["id"] = CODEX_ID.into();
    serve_registry(&host, &registry(vec![entry]));
    let status = installer(toolchain()).status(&host.context());
    let (message, retryable, _) = error(&status);
    assert_eq!(
        message,
        "the ACP Registry's entry for Codex can't be used: it isn't distributed as an npm package"
    );
    assert!(!retryable);
}

#[test]
fn pnpm_failures_say_what_went_wrong_and_whether_to_retry() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    serve_codex(&host, "2.12.1");
    users_tools(&host, dir.path(), "22.11.0");
    let fake: FakePnpm = fake_pnpm_install(
        &host,
        PnpmBehaviour::Fail(
            "Error: ERR_PNPM_NO_MATCHING_VERSION\n\n  × No matching version found for @agentclientprotocol/codex-acp@2.12.1\n  help: check the registry\n",
        ),
    );
    let installer = installer(toolchain());
    install(&installer, &ctx).unwrap_err();
    let status = installer.status(&ctx);
    let (message, retryable, _) = error(&status);
    assert_eq!(
        message,
        "pnpm couldn't install Codex 2.12.1: No matching version found for @agentclientprotocol/codex-acp@2.12.1"
    );
    assert!(!retryable);

    fake.set(PnpmBehaviour::Fail(OFFLINE));
    let err = install(&installer, &ctx).unwrap_err();
    assert!(err.to_string().contains("ECONNRESET"), "{err}");
    assert!(error(&installer.status(&ctx)).1);
    assert!(versions_on_disk(&host).is_empty());
}
