//! Finding the user's Node.js and pnpm, and Bruk's own copies of them, through the module test
//! host: shims and `cmd-shim` scripts resolved to the real binaries, what's passed over and why,
//! verified downloads from nodejs.org and the npm registry, the pnpm settings, and the settings
//! page's rows and buttons.

mod support;

use std::{fs, path::Path};

use factory_acp::{
    install::{InstallError, VERSIONS_DIR},
    toolchain::{
        CHOICES_FILE, NODE_INDEX_URL, NODE_USE_BRUKS_ACTION, NODE_USE_MINE_ACTION,
        PNPM_USE_BRUKS_ACTION, REDETECT_ACTION, RUNTIMES_DIR, SearchConfig, Tool, ToolChoice,
        ToolOrigin, Toolchain,
    },
};
use factory_module_api::{
    CancelToken, NoProgress,
    services::{Checksum, HttpError, ProcessOutput, ProcessSpec},
    settings::{SettingActionOutcome, SettingsItem},
    testing::{RecordingProgress, TestHost},
};
use support::npm::{
    BINARY, BRUKS_NODE, BRUKS_PNPM, NODE_TARBALL_URL, answer_version, host, link, put, serve_node,
    serve_node_with, serve_pnpm, serve_pnpm_with, sri, toolchain, user_node, user_pnpm,
};

fn cancel() -> CancelToken {
    CancelToken::new()
}

/// The probes the toolchain ran of `program`.
fn probes_of(host: &TestHost, program: &Path) -> Vec<ProcessSpec> {
    host.process()
        .specs()
        .into_iter()
        .filter(|spec| spec.program == program)
        .collect()
}

fn passed_over(toolchain: &Toolchain, host: &TestHost, tool: Tool) -> Vec<String> {
    toolchain
        .detect(&host.context(), &cancel())
        .passed_over(tool)
        .map(|passed| passed.describe())
        .collect()
}

#[test]
fn finds_the_users_node_on_the_login_shell_path_and_runs_the_binary_behind_its_shim() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    let bin = dir.path().join("shims");
    host.process()
        .set_login_shell_path([bin.clone(), "/usr/bin".into()]);
    let real = user_node(&host, &bin, dir.path(), "22.11.0");
    let toolchain = toolchain();

    let detection = toolchain.detect(&ctx, &cancel());
    let node = detection.node.unwrap();
    assert_eq!(node.version, "22.11.0");
    assert_eq!(node.program, real);
    assert_eq!(node.found_at, bin.join("node"));

    // The shim ran from Bruk's folder, not a repository with its own .nvmrc, with the login
    // shell's PATH so it finds its version manager.
    let probe = &probes_of(&host, &bin.join("node"))[0];
    assert_eq!(probe.args[0], "-e");
    assert_eq!(
        probe.current_dir.as_deref(),
        Some(host.storage().cache_root().as_path())
    );
    let path = &probe.env["PATH"];
    assert!(
        path.starts_with(&format!("{}:/usr/bin", bin.display())),
        "{path}"
    );
    assert!(path.ends_with("/bin:/usr/sbin:/sbin"), "{path}");

    let selection = toolchain.node(&ctx, None, &cancel());
    let selected = selection.selected.unwrap();
    assert_eq!(selected.origin, ToolOrigin::User);
    assert_eq!(selected.program, real);
    assert!(selected.lease.is_none());
    assert_eq!(selection.note, None);

    // Asked once, then remembered.
    toolchain.detect(&ctx, &cancel());
    toolchain.node(&ctx, None, &cancel());
    assert_eq!(probes_of(&host, &bin.join("node")).len(), 1);
}

#[test]
fn passes_over_node_older_than_22_and_keeps_looking() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let old = dir.path().join("old");
    let newer = dir.path().join("newer");
    host.process()
        .set_login_shell_path([old.clone(), newer.clone()]);
    user_node(&host, &old, &dir.path().join("a"), "20.11.0");
    let real = user_node(&host, &newer, &dir.path().join("b"), "24.1.0");
    let toolchain = toolchain();

    let detection = toolchain.detect(&host.context(), &cancel());
    assert_eq!(detection.node.unwrap().program, real);
    assert_eq!(
        passed_over(&toolchain, &host, Tool::Node),
        [format!(
            "Node.js 20.11.0 at {} is older than Node.js 22",
            old.join("node").display()
        )]
    );
}

#[test]
fn looks_in_the_usual_folders_after_the_login_shell_path() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let nvm = dir.path().join("home/.nvm/versions/node");
    user_node(
        &host,
        &nvm.join("v22.11.0/bin"),
        &dir.path().join("a"),
        "22.11.0",
    );
    let newest = user_node(
        &host,
        &nvm.join("v24.2.0/bin"),
        &dir.path().join("b"),
        "24.2.0",
    );
    let toolchain = Toolchain::with_search(
        SearchConfig::from_environment()
            .with_home(dir.path().join("home"))
            .with_dirs(
                SearchConfig::usual_dirs(Some(&dir.path().join("home")))
                    .into_iter()
                    .filter(|folder| folder.starts_with(dir.path())),
            ),
    );
    let detection = toolchain.detect(&host.context(), &cancel());
    assert_eq!(detection.node.unwrap().program, newest);
}

#[test]
fn a_node_that_cant_say_what_it_is_is_passed_over() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let bin = dir.path().join("bin");
    host.process().set_login_shell_path([bin.clone()]);
    put(&bin.join("node"), "#!/bin/sh\n");
    let toolchain = toolchain();
    assert!(toolchain.detect(&host.context(), &cancel()).node.is_none());
    let reasons = passed_over(&toolchain, &host, Tool::Node);
    assert_eq!(reasons.len(), 1);
    assert!(reasons[0].contains("couldn't be run"), "{reasons:?}");
}

#[test]
fn follows_a_cmd_shim_script_to_pnpms_own_binary_and_runs_it_with_brukss_settings() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    let bin = dir.path().join("Library/pnpm/bin");
    host.process().set_login_shell_path([bin.clone()]);
    let binary = user_pnpm(&host, &bin, dir.path(), "12.21.0");
    let toolchain = toolchain();

    let pnpm = toolchain.detect(&ctx, &cancel()).pnpm.unwrap();
    assert_eq!(pnpm.version, "12.21.0");
    assert_eq!(pnpm.program, binary);
    assert_eq!(pnpm.found_at, bin.join("pnpm"));

    let probe = &probes_of(&host, &binary)[0];
    assert_eq!(probe.args, ["--version"]);
    assert_eq!(
        probe.current_dir.as_deref(),
        Some(host.storage().cache_root().as_path())
    );
    let home = host.storage().cache_root().join("pnpm/home");
    assert_eq!(probe.env["PNPM_CONFIG_HOME"], home.display().to_string());
    assert!(home.is_dir());
    for removed in [
        "pnpm_config_store_dir",
        "PNPM_CONFIG_REGISTRY",
        "npm_config_registry",
        "NPM_CONFIG_USERCONFIG",
    ] {
        assert!(probe.removes_var(removed), "{removed}");
    }
    assert!(!probe.removes_var("PNPM_CONFIG_HOME"));
    assert!(
        host.process()
            .resolve_env(probe)
            .unwrap()
            .contains_key("PNPM_CONFIG_HOME")
    );
}

#[cfg(unix)]
#[test]
fn passes_over_corepack_other_majors_scripts_and_version_manager_shims() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let root = dir.path();
    let dirs = ["corepack", "script", "ten", "volta"].map(|name| root.join(name));
    host.process().set_login_shell_path(dirs.clone());

    // `corepack enable` links pnpm to Corepack's own script.
    put(
        &root.join("lib/node_modules/corepack/dist/pnpm.js"),
        "#!/usr/bin/env node\n",
    );
    link(
        root.join("lib/node_modules/corepack/dist/pnpm.js"),
        &dirs[0].join("pnpm"),
    );
    // A script that isn't a cmd-shim.
    put(
        &dirs[1].join("pnpm"),
        "#!/bin/sh\nexec node pnpm.cjs \"$@\"\n",
    );
    // pnpm 10's binary.
    put(&root.join("pnpm10/pnpm"), BINARY);
    link(root.join("pnpm10/pnpm"), &dirs[2].join("pnpm"));
    answer_version(
        &host,
        fs::canonicalize(root.join("pnpm10/pnpm")).unwrap(),
        "10.4.0",
    );
    // Volta's shim, a binary of its own that picks a version when it runs.
    put(&root.join("volta/volta-shim"), BINARY);
    link(root.join("volta/volta-shim"), &dirs[3].join("pnpm"));
    let toolchain = toolchain();

    assert!(toolchain.detect(&host.context(), &cancel()).pnpm.is_none());
    let reasons = passed_over(&toolchain, &host, Tool::Pnpm);
    let at = |index: usize| dirs[index].join("pnpm").display().to_string();
    assert_eq!(
        reasons,
        [
            format!(
                "pnpm at {} is Corepack's, and Bruk doesn't use Corepack",
                at(0)
            ),
            format!("pnpm at {} is a script, not pnpm's own binary", at(1)),
            format!("pnpm 10.4.0 at {} isn't pnpm 12", at(2)),
            format!(
                "pnpm at {} runs {}, not pnpm's own binary",
                at(3),
                fs::canonicalize(root.join("volta/volta-shim"))
                    .unwrap()
                    .display()
            ),
        ]
    );

    let note = toolchain.pnpm(&host.context(), &cancel()).note.unwrap();
    assert!(
        note.starts_with("Bruk didn't find pnpm 12 of yours, so it uses its own copy."),
        "{note}"
    );
    assert!(note.contains("isn't pnpm 12."), "{note}");
}

#[test]
fn with_corepack_root_set_every_pnpm_is_corepacks() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let bin = dir.path().join("bin");
    host.process().set_login_shell_path([bin.clone()]);
    user_pnpm(&host, &bin, dir.path(), "12.21.0");
    let toolchain =
        Toolchain::with_search(SearchConfig::login_shell_only().with_corepack_root(true));
    assert!(toolchain.detect(&host.context(), &cancel()).pnpm.is_none());
    assert!(
        passed_over(&toolchain, &host, Tool::Pnpm)[0]
            .ends_with("is Corepack's, and Bruk doesn't use Corepack")
    );
}

#[test]
fn downloads_the_latest_node_lts_checked_against_its_shasums() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    let tarball = serve_node(&host);
    let toolchain = toolchain();

    let selection = toolchain.node(&ctx, None, &cancel());
    assert!(selection.selected.is_none());
    assert!(
        selection
            .note
            .unwrap()
            .starts_with("Bruk didn't find Node.js 22 or later of yours")
    );

    let progress = RecordingProgress::new();
    let node = toolchain
        .ensure_node(&ctx, None, &progress, &cancel())
        .unwrap();
    assert_eq!(node.version, BRUKS_NODE);
    assert_eq!(node.origin, ToolOrigin::Bruk);
    let folder = host
        .storage()
        .data_root()
        .join(RUNTIMES_DIR)
        .join("node")
        .join(VERSIONS_DIR)
        .join(BRUKS_NODE);
    assert_eq!(
        node.program,
        folder.join("node-v26.13.1-darwin-arm64/bin/node")
    );
    assert!(
        folder
            .join("node-v26.13.1-darwin-arm64/README.md")
            .is_file()
    );
    assert!(node.lease.is_some());

    let downloads = host.http().downloads();
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].url, NODE_TARBALL_URL);
    assert_eq!(
        downloads[0].checksum,
        Some(Checksum::Sha256Hex(support::sha256_hex(&tarball)))
    );
    // The archive doesn't stay in the cache once unpacked.
    assert!(!downloads[0].destination.exists());
    let phases: Vec<String> = progress
        .reports()
        .into_iter()
        .map(|report| report.phase)
        .collect();
    assert!(
        phases.contains(&"Downloading Node.js 26.13.1".to_owned()),
        "{phases:?}"
    );
    assert!(
        phases.contains(&"Checking Node.js 26.13.1".to_owned()),
        "{phases:?}"
    );

    // It ran on its own before it was kept.
    assert!(host.process().specs().iter().any(|spec| {
        spec.program
            .ends_with("node-v26.13.1-darwin-arm64/bin/node")
            && spec.args == ["--version"]
    }));

    // Offline, the copy Bruk has does.
    host.http().fail(
        NODE_INDEX_URL,
        HttpError::Network {
            url: NODE_INDEX_URL.into(),
            message: "offline".into(),
        },
    );
    let again = toolchain
        .ensure_bruks(&ctx, Tool::Node, &NoProgress, &cancel())
        .unwrap();
    assert_eq!(again.version, BRUKS_NODE);
    assert_eq!(host.http().downloads().len(), 1);
}

#[test]
fn node_that_doesnt_match_its_shasums_isnt_installed() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    serve_node_with(&host, Some(&"a".repeat(64)));
    let err = toolchain()
        .ensure_bruks(&host.context(), Tool::Node, &NoProgress, &cancel())
        .unwrap_err();
    assert!(
        matches!(&err, InstallError::VerificationFailed { reference, .. } if reference == "nodejs.org's SHASUMS256.txt"),
        "{err}"
    );
    assert!(err.is_retryable());
    assert!(
        !host
            .storage()
            .data_root()
            .join(RUNTIMES_DIR)
            .join("node")
            .join(VERSIONS_DIR)
            .join(BRUKS_NODE)
            .exists()
    );
}

#[test]
fn node_without_a_checksum_isnt_installed() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    serve_node(&host);
    host.http().respond(
        support::npm::NODE_SHASUMS_URL,
        factory_module_api::testing::HttpFixture::ok("abc  node-v26.13.1-darwin-x64.tar.gz\n"),
    );
    let err = toolchain()
        .ensure_bruks(&host.context(), Tool::Node, &NoProgress, &cancel())
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("has no SHA-256 for node-v26.13.1-darwin-arm64.tar.gz"),
        "{err}"
    );
    assert!(!err.is_retryable());
    assert!(host.http().downloads().is_empty());
}

#[test]
fn downloads_the_newest_pnpm_12_a_day_old_checked_against_its_integrity() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    let tarball = serve_pnpm(&host);
    let toolchain = toolchain();

    let pnpm = toolchain.ensure_pnpm(&ctx, &NoProgress, &cancel()).unwrap();
    // Not 12.25.0 (an hour old), the release candidate, or 13.
    assert_eq!(pnpm.version, BRUKS_PNPM);
    assert_eq!(pnpm.origin, ToolOrigin::Bruk);
    let folder = host
        .storage()
        .data_root()
        .join(RUNTIMES_DIR)
        .join("pnpm")
        .join(VERSIONS_DIR)
        .join(BRUKS_PNPM);
    assert_eq!(pnpm.program, folder.join("package/pnpm"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&pnpm.program).unwrap().permissions().mode() & 0o111,
            0o111
        );
    }
    let downloads = host.http().downloads();
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].checksum, Some(Checksum::Sri(sri(&tarball))));

    // The binary ran on its own, with the same settings as any pnpm Bruk runs.
    let check = host
        .process()
        .specs()
        .into_iter()
        .find(|spec| spec.program.ends_with("package/pnpm"))
        .unwrap();
    assert_eq!(check.args, ["--version"]);
    assert!(check.env.contains_key("PNPM_CONFIG_HOME"));
}

#[test]
fn pnpm_that_doesnt_match_its_integrity_isnt_installed() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    serve_pnpm_with(&host, Some(&sri(b"something else")));
    let err = toolchain()
        .ensure_bruks(&host.context(), Tool::Pnpm, &NoProgress, &cancel())
        .unwrap_err();
    assert!(
        matches!(&err, InstallError::VerificationFailed { reference, .. } if reference == "the npm registry's integrity hash"),
        "{err}"
    );
}

#[test]
fn installs_get_brukss_store_no_release_wait_and_the_node_version_with_engine_strict() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let settings = toolchain()
        .workspace_settings(&host.context(), "22.11.0")
        .unwrap();
    let store = host.storage().cache_root().join("pnpm/store");
    assert!(store.is_dir());
    let lines: Vec<&str> = settings
        .lines()
        .filter(|line| !line.starts_with('#'))
        .collect();
    assert_eq!(
        lines,
        [
            "pmOnFail: ignore".to_owned(),
            format!("storeDir: \"{}\"", store.display()),
            "minimumReleaseAge: 0".to_owned(),
            "nodeVersion: \"22.11.0\"".to_owned(),
            "engineStrict: true".to_owned(),
        ]
    );
}

fn items(toolchain: &Toolchain, host: &TestHost) -> Vec<(String, String)> {
    toolchain
        .settings_items(&host.context(), None)
        .into_iter()
        .map(|item| match item {
            SettingsItem::InfoRow(row) => (row.id, row.value),
            SettingsItem::Notice(notice) => (notice.id, notice.body),
            SettingsItem::Action(action) => (action.id, action.label),
            other => (other.id().to_owned(), String::new()),
        })
        .collect()
}

#[test]
fn the_settings_page_shows_what_runs_and_switches_between_mine_and_brukss() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    let bin = dir.path().join("bin");
    host.process().set_login_shell_path([bin.clone()]);
    let node = user_node(&host, &bin, dir.path(), "22.11.0");
    let pnpm = user_pnpm(&host, &bin, dir.path(), "12.21.0");
    let toolchain = toolchain();

    let pair = |id: &str, value: String| (id.to_owned(), value);
    assert_eq!(
        items(&toolchain, &host),
        [
            pair("toolchain_node", "22.11.0 (yours)".into()),
            pair("toolchain_node_path", node.display().to_string()),
            pair(NODE_USE_BRUKS_ACTION, "Use Bruk's copy".into()),
            pair("toolchain_pnpm", "12.21.0 (yours)".into()),
            pair("toolchain_pnpm_path", pnpm.display().to_string()),
            pair(PNPM_USE_BRUKS_ACTION, "Use Bruk's copy".into()),
            pair(REDETECT_ACTION, "Re-detect".into()),
        ]
    );

    assert_eq!(
        toolchain
            .invoke_setting_action(&ctx, NODE_USE_BRUKS_ACTION)
            .unwrap()
            .unwrap(),
        SettingActionOutcome::RefreshSchema
    );
    assert_eq!(toolchain.choices(&ctx).node, ToolChoice::Bruks);
    let saved = fs::read_to_string(
        host.storage()
            .data_root()
            .join(RUNTIMES_DIR)
            .join(CHOICES_FILE),
    )
    .unwrap();
    assert!(saved.contains("\"bruks\""), "{saved}");
    let shown = items(&toolchain, &host);
    assert_eq!(
        shown[0],
        pair(
            "toolchain_node",
            "Bruk's copy, downloaded with the next install".into()
        )
    );
    assert_eq!(shown[1], pair(NODE_USE_MINE_ACTION, "Use mine".into()));

    // The choice is read from disk, so another toolchain (after a relaunch) has it too.
    assert_eq!(
        support::npm::toolchain().choices(&ctx).node,
        ToolChoice::Bruks
    );

    let probes = host.process().specs().len();
    toolchain
        .invoke_setting_action(&ctx, NODE_USE_MINE_ACTION)
        .unwrap()
        .unwrap();
    assert_eq!(toolchain.choices(&ctx).node, ToolChoice::Mine);
    assert!(
        host.process().specs().len() > probes,
        "Use mine looks again"
    );
    assert_eq!(
        items(&toolchain, &host)[0],
        pair("toolchain_node", "22.11.0 (yours)".into())
    );

    let probes = host.process().specs().len();
    assert_eq!(
        toolchain
            .invoke_setting_action(&ctx, REDETECT_ACTION)
            .unwrap()
            .unwrap(),
        SettingActionOutcome::RefreshSchema
    );
    assert!(host.process().specs().len() > probes);
    assert!(
        toolchain
            .invoke_setting_action(&ctx, "something_else")
            .is_none()
    );
}

#[test]
fn a_copy_that_has_gone_is_looked_for_again() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    let bin = dir.path().join("bin");
    host.process().set_login_shell_path([bin.clone()]);
    let node = user_node(&host, &bin, dir.path(), "22.11.0");
    let toolchain = toolchain();
    assert!(toolchain.node(&ctx, None, &cancel()).selected.is_some());

    // Uninstalled since.
    fs::remove_file(&node).unwrap();
    let selection = toolchain.node(&ctx, None, &cancel());
    assert!(selection.selected.is_none());
    assert!(selection.note.is_some());
}

/// BRUK-912: Homebrew relinks `bin/node` to a rebuild of the same version and leaves the old
/// build on disk. The probe of the link reports whichever build it points at now, as Node.js's
/// `process.execPath` does.
#[cfg(unix)]
#[test]
fn a_node_whose_symlink_now_points_at_another_build_is_looked_for_again() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path());
    let ctx = host.context();
    let bin = dir.path().join("homebrew/bin");
    host.process().set_login_shell_path([bin.clone()]);
    let cellar = dir.path().join("homebrew/Cellar/node");
    let old = cellar.join("26.15.1/bin/node");
    let new = cellar.join("26.15.1_1/bin/node");
    put(&old, BINARY);
    put(&new, BINARY);
    let found_at = bin.join("node");
    link(&old, &found_at);
    {
        let found_at = found_at.clone();
        host.process().respond_with(move |spec: &ProcessSpec| {
            (spec.program == found_at && spec.args.first().map(String::as_str) == Some("-e")).then(
                || {
                    let exec_path = fs::canonicalize(&found_at).unwrap();
                    Ok(ProcessOutput::ok(format!(
                        "\n__BRUK_NODE__{}\n",
                        serde_json::json!({ "version": "v26.15.1", "execPath": exec_path })
                    )))
                },
            )
        });
    }
    let old = fs::canonicalize(&old).unwrap();
    let new = fs::canonicalize(&new).unwrap();
    let toolchain = toolchain();

    let selected = toolchain.node(&ctx, None, &cancel()).selected.unwrap();
    assert_eq!(selected.program, old);

    // Unchanged, it isn't asked again.
    toolchain.node(&ctx, None, &cancel());
    assert_eq!(probes_of(&host, &found_at).len(), 1);

    // Relinked to the rebuild; the old build is still there.
    fs::remove_file(&found_at).unwrap();
    link(&new, &found_at);
    assert!(old.is_file());

    let selection = toolchain.node(&ctx, None, &cancel());
    let selected = selection.selected.unwrap();
    assert_eq!(
        selected.program, new,
        "the next launch should use the build the link points at now"
    );
    assert_eq!(selected.origin, ToolOrigin::User);
    assert_eq!(selected.version, "26.15.1");
    assert_eq!(selection.note, None);
    assert_eq!(
        probes_of(&host, &found_at).len(),
        2,
        "looked for once more, after the link changed"
    );

    // And remembered again.
    toolchain.node(&ctx, None, &cancel());
    assert_eq!(probes_of(&host, &found_at).len(), 2);

    // "Use Bruk's copy" still wins over the user's Node.js, without asking it again.
    toolchain
        .set_choice(&ctx, Tool::Node, ToolChoice::Bruks)
        .unwrap();
    assert!(toolchain.node(&ctx, None, &cancel()).selected.is_none());
    assert_eq!(probes_of(&host, &found_at).len(), 2);
}
