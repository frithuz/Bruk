//! Install and interrupt a second, independent module in the packaged Dev app.
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

use factory_modules::ModuleHost;
use factory_types::ChildCommand;
use nsh_testing::Headless;
use serde_json::json;

use super::LIMIT;

const ID: &str = "fixture.lifecycle";
const ROW: &str = "id:prefs-module-row-fixture-lifecycle";
const APPROVE: &str = "id:prefs-module-fixture-lifecycle-approve";
const REPLACE: &str = "id:prefs-module-fixture-lifecycle-replace";
const SWITCH: &str = "id:prefs-module-fixture-lifecycle-switch";
const RESCAN: &str = "id:prefs-module-rescan";

type Check = Result<(), &'static str>;

fn package(dir: &Path, version: u8) -> Check {
    let mut access = vec![json!({"kind":"settings"})];
    if version >= 3 {
        access.push(json!({"kind":"network", "hosts":["offline.invalid"]}));
    }
    let package = json!({
        "protocol":{"major":1,"minor":0}, "entrypoint":"check",
        "manifest":{"id":ID, "name":"Lifecycle", "version":version.to_string(),
            "api_version":{"major":0,"minor":6}, "capabilities":access,
            "contributions":{"settings_pane":true}}
    });
    fs::create_dir_all(dir)
        .and_then(|()| fs::write(dir.join("module.json"), package.to_string()))
        .and_then(|()| fs::write(dir.join("check"), include_bytes!("lifecycle.py")))
        .and_then(|()| fs::set_permissions(dir.join("check"), fs::Permissions::from_mode(0o755)))
        .map_err(|_| "write lifecycle fixture")
}

fn click(app: &mut Headless, selector: &'static str) -> Check {
    app.wait_for_within(selector, LIMIT)
        .and_then(|()| app.press(selector))
        .map_err(|_| selector)
}

fn running(app: &mut Headless, version: u8) -> Check {
    let action = format!("id:prefs-module-fixture-lifecycle-setting-action-v{version}");
    app.wait_for_within(&action, LIMIT)
        .map_err(|_| "active package version")
}

pub(super) fn verify(app: &mut Headless, host: &ModuleHost, root: &Path) -> Check {
    let source = root.join("download");
    let modules = root.join("modules");
    let installed = modules.join("external").join(ID);
    let history = modules.join("lifecycle.log");
    package(&source, 1)?;
    let zip = ChildCommand::new("/usr/bin/zip")
        .current_dir(&source)
        .env_clear()
        .args(["-q", "../fixture.zip", "module.json", "check"])
        .timeout(LIMIT)
        .run();
    if !zip.is_ok_and(|out| out.success()) {
        return Err("build fixture ZIP");
    }
    app.press_key("mod+,").map_err(|_| "open settings")?;
    click(app, "id:prefs-tab-modules")?;
    app.on_pick_paths(vec![root.join("fixture.zip")])
        .map_err(|_| "choose ZIP")?;
    click(app, "id:prefs-module-install")?;
    app.wait_for_within(APPROVE, LIMIT)
        .map_err(|_| "ZIP review")?;
    if history.exists() || !installed.join("check").is_file() {
        return Err("ZIP started before approval or was not installed");
    }
    click(app, APPROVE)?;
    running(app, 1)?;

    // Inherited trust, followed by a broader request that must block startup.
    for version in [2, 3] {
        package(&source, version)?;
        app.on_pick_paths(vec![source.clone()])
            .map_err(|_| "choose replacement")?;
        click(app, REPLACE)?;
        if version == 3 {
            app.wait_for_within(APPROVE, LIMIT)
                .map_err(|_| "expanded grant")?;
            if host.native_revision(ID).is_some() || !app.shows("offline.invalid") {
                return Err("expanded access not gated");
            }
            click(app, APPROVE)?;
        }
        running(app, version)?;
    }
    click(app, SWITCH)?;
    app.wait_for_within("id:prefs-module-fixture-lifecycle-off", LIMIT)
        .map_err(|_| "turn off")?;
    click(app, SWITCH)?;
    running(app, 3)?;
    click(app, "id:prefs-module-fixture-lifecycle-uninstall")?;
    click(app, "id:prefs-module-fixture-lifecycle-confirm-uninstall")?;
    app.wait_for_gone(ROW, LIMIT).map_err(|_| "uninstall")?;
    if installed.exists() || host.native_revision(ID).is_some() {
        return Err("package or provider survived uninstall");
    }

    // A duplicate folder cannot claim this ID. A valid static manifest cannot
    // hide a peer that reports an incompatible protocol in its live declaration.
    package(&installed, 4)?;
    package(&modules.join("external/duplicate"), 4)?;
    click(app, RESCAN)?;
    click(app, ROW)?;
    click(app, APPROVE)?;
    app.wait_for_within("id:prefs-module-fixture-lifecycle-error", LIMIT)
        .map_err(|_| "incompatible handshake")?;
    if host.package_failures().len() != 1 || host.native_revision(ID).is_some() {
        return Err("duplicate or incompatible registration");
    }
    package(&installed, 5)?;
    click(app, RESCAN)?;
    running(app, 5)?;
    let outage = modules.join("outage");
    fs::write(&outage, "").map_err(|_| "simulate outage")?;
    click(app, "id:prefs-module-fixture-lifecycle-setting-action-v5")?;
    let restart = "id:prefs-module-fixture-lifecycle-restart";
    app.wait_for_within(restart, LIMIT)
        .map_err(|_| "automatic restart limit")?;
    fs::remove_file(outage).map_err(|_| "end outage")?;
    click(app, restart)?;
    running(app, 5)?;

    // Leave a module and its descendant ignoring SIGTERM for the real quit hook.
    package(&source, 6)?;
    app.on_pick_paths(vec![source])
        .map_err(|_| "choose hung fixture")?;
    click(app, REPLACE)?;
    running(app, 6)?;
    app.press_window_close("preferences")
        .map_err(|_| "close settings")?;
    let trace = fs::read_to_string(history).map_err(|_| "read launch history")?;
    let versions: Vec<_> = trace
        .lines()
        .filter(|line| line.starts_with("start "))
        .filter_map(|line| line.split_whitespace().last())
        .collect();
    if versions != ["1", "2", "3", "3", "4", "5", "5", "5", "5", "5", "6"]
        || trace.matches("effect ").count() != 1
        || trace.matches("helper ").count() != 1
        || host.native_revision("fixture.parity").is_none()
    {
        return Err("unexpected starts, replay or interference");
    }
    app.press_window_close("main").map_err(|_| "quit desktop")?;
    if !app.quit() {
        return Err("desktop did not quit");
    }
    Ok(())
}
