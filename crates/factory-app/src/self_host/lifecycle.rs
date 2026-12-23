//! Install and interrupt a second, independent module in the packaged Dev app.
use std::{collections::HashSet, fs, io::Write, path::Path};

use factory_modules::ModuleHost;
use nsh_testing::Headless;
use serde_json::json;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use super::{LIMIT, ModuleFixture};

const ID: &str = "fixture.lifecycle";
const ROW: &str = "id:prefs-module-row-fixture-lifecycle";
const APPROVE: &str = "id:prefs-module-fixture-lifecycle-approve";
const REPLACE: &str = "id:prefs-module-fixture-lifecycle-replace";
const SWITCH: &str = "id:prefs-module-fixture-lifecycle-switch";
const RESCAN: &str = "id:prefs-module-rescan";

type Check = Result<(), &'static str>;

fn manifest(version: u8) -> String {
    let mut access = vec![json!({"kind":"settings"})];
    if version >= 3 {
        access.push(json!({"kind":"network", "hosts":["offline.invalid"]}));
    }
    json!({
        "protocol":{"major":1,"minor":0}, "entrypoint":"check",
        "manifest":{"id":ID, "name":"Lifecycle", "version":version.to_string(),
            "api_version":{"major":0,"minor":6}, "capabilities":access,
            "contributions":{"settings_pane":true}}
    })
    .to_string()
}

fn package(dir: &Path, version: u8, peer: &ModuleFixture) -> Check {
    fs::create_dir(dir)
        .and_then(|()| fs::write(dir.join("module.json"), manifest(version)))
        .map_err(|_| "write lifecycle fixture")?;
    peer.install(&dir.join("check"))
}

fn archive(path: &Path, peer: &ModuleFixture) -> zip::result::ZipResult<()> {
    let mut zip = ZipWriter::new(fs::File::create_new(path)?);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("module.json", options.unix_permissions(0o600))?;
    zip.write_all(manifest(1).as_bytes())?;
    zip.start_file("check", options.unix_permissions(0o700))?;
    zip.write_all(&peer.0)?;
    zip.finish()?;
    Ok(())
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

pub(super) fn verify(
    app: &mut Headless,
    host: &ModuleHost,
    root: &Path,
    peer: &ModuleFixture,
) -> Check {
    let modules = root.join("modules");
    let installed = modules.join("external").join(ID);
    let history = modules.join("lifecycle.log");
    let zip = root.join("fixture.zip");
    archive(&zip, peer).map_err(|_| "build fixture ZIP")?;
    app.press_key("mod+,").map_err(|_| "open settings")?;
    click(app, "id:prefs-tab-modules")?;
    app.on_open_dialog(vec![zip]).map_err(|_| "choose ZIP")?;
    click(app, "id:prefs-module-install")?;
    app.wait_for_within(APPROVE, LIMIT)
        .map_err(|_| "ZIP review")?;
    if history.exists() || !fs::read(installed.join("check")).is_ok_and(|data| data == peer.0) {
        return Err("ZIP started before approval or was not installed");
    }
    click(app, APPROVE)?;
    running(app, 1)?;

    // Inherited trust, followed by a broader request that must block startup.
    for version in [2, 3] {
        let source = root.join(format!("download-{version}"));
        package(&source, version, peer)?;
        app.on_open_dialog(vec![source.join("module.json")])
            .map_err(|_| "choose replacement")?;
        click(app, REPLACE)?;
        if version == 3 {
            app.wait_for_within(APPROVE, LIMIT)
                .map_err(|_| "expanded grant")?;
            if host.native_revision(ID).is_some()
                || !app.shows("offline.invalid")
                || !fs::read_to_string(&history).is_ok_and(|log| log.lines().count() == 2)
            {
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
    let duplicate = modules.join("external/duplicate");
    package(&installed, 4, peer)?;
    package(&duplicate, 4, peer)?;
    click(app, RESCAN)?;
    click(app, ROW)?;
    click(app, APPROVE)?;
    app.wait_for_within("id:prefs-module-fixture-lifecycle-error", LIMIT)
        .map_err(|_| "incompatible handshake")?;
    let failures = host.package_failures();
    if failures.len() != 1
        || failures[0].path != duplicate
        || !failures[0].reason.contains("Duplicate module ID")
        || host.native_revision(ID).is_some()
    {
        return Err("duplicate or incompatible registration");
    }
    // Only the version changes. Leave the installed, signed entry point intact.
    fs::write(installed.join("module.json"), manifest(5)).map_err(|_| "update fixture version")?;
    click(app, RESCAN)?;
    running(app, 5)?;
    let outage = modules.join("outage");
    fs::write(&outage, "").map_err(|_| "simulate outage")?;
    click(app, "id:prefs-module-fixture-lifecycle-setting-action-v5")?;
    let restart = "id:prefs-module-fixture-lifecycle-restart";
    app.wait_for_within(restart, LIMIT)
        .map_err(|_| "automatic restart limit")?;
    if host.native_revision(ID).is_some() {
        return Err("module running during outage");
    }
    fs::remove_file(outage).map_err(|_| "end outage")?;
    click(app, restart)?;
    running(app, 5)?;

    // Leave a module and its descendant ignoring SIGTERM for the real quit hook.
    let source = root.join("download-6");
    package(&source, 6, peer)?;
    app.on_open_dialog(vec![source.join("module.json")])
        .map_err(|_| "choose hung fixture")?;
    click(app, REPLACE)?;
    running(app, 6)?;
    app.press_window_close("preferences")
        .map_err(|_| "close settings")?;
    if host.native_revision("fixture.parity").is_none() {
        return Err("lifecycle interfered with contribution fixture");
    }
    app.press_window_close("main").map_err(|_| "quit desktop")?;
    if !app.quit() {
        return Err("desktop did not quit");
    }
    check_events(&fs::read_to_string(history).map_err(|_| "read launch history")?)
}

fn check_events(trace: &str) -> Check {
    let mut pids = HashSet::new();
    let mut last = None;
    let mut lines = trace.lines();
    for (event, version) in [
        ("start", "1"),
        ("start", "2"),
        ("start", "3"),
        ("start", "3"),
        ("start", "4"),
        // One action, three failed automatic restarts, one manual restart.
        ("start", "5"),
        ("effect", "5"),
        ("start", "5"),
        ("start", "5"),
        ("start", "5"),
        ("start", "5"),
        ("start", "6"),
        ("helper", "6"),
    ] {
        let mut fields = lines.next().ok_or("missing lifecycle peer")?.split(' ');
        let kind = fields.next();
        let pid = fields
            .next()
            .and_then(|p| p.parse::<i32>().ok())
            .filter(|id| *id > 0)
            .ok_or("invalid lifecycle pid")?;
        if kind != Some(event) || fields.next() != Some(version) || fields.next().is_some() {
            return Err("unexpected lifecycle starts or replay");
        }
        if event == "effect" {
            if last != Some(pid) {
                return Err("action from wrong peer");
            }
        } else if !pids.insert(pid) {
            return Err("duplicate lifecycle pid");
        }
        last = Some(pid);
    }
    if lines.next().is_some() {
        return Err("unexpected lifecycle event");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn zip_contains_only_the_pinned_executable_and_declaration() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fixture.zip");
        let peer = ModuleFixture(b"\x00original\xff".to_vec());
        archive(&path, &peer).unwrap();
        assert!(archive(&path, &ModuleFixture(vec![])).is_err());
        let mut zip = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
        assert_eq!(zip.len(), 2);
        for (name, mode, expected) in [
            ("module.json", 0o600, manifest(1).into_bytes()),
            ("check", 0o700, peer.0),
        ] {
            let mut file = zip.by_name(name).unwrap();
            assert_eq!(file.unix_mode().unwrap() & 0o777, mode);
            let mut data = Vec::new();
            file.read_to_end(&mut data).unwrap();
            assert_eq!(data, expected);
        }
    }

    #[test]
    fn restarts_allow_one_effect_and_one_distinct_descendant() {
        let valid = "start 1 1\nstart 2 2\nstart 3 3\nstart 4 3\nstart 5 4\n\
                     start 6 5\neffect 6 5\nstart 7 5\nstart 8 5\nstart 9 5\n\
                     start 10 5\nstart 11 6\nhelper 12 6\n";
        check_events(valid).unwrap();
        for bad in [
            valid.replace("start 8 5\n", ""),
            valid.replace("start 7 5", "start 7 5\nstart 13 5"),
            valid.replace("effect 6 5", "effect 6 5\neffect 6 5"),
            valid.replace("effect 6 5", "effect 7 5"),
            valid.replace("helper 12 6", "helper 11 6"),
            valid.replace("helper 12 6", ""),
            format!("{valid}effect 10 5\n"),
        ] {
            assert!(check_events(&bad).is_err(), "{bad}");
        }
    }
}
