//! One approved process contributes to the actual Dev window and its module host.
use std::{fs, path::Path};

use factory_module_api::{API_VERSION, CancelToken, steps::StepExecOutcome};
use factory_modules::{ModuleHost, StepRunRequest};
use nsh_testing::Headless;
use serde_json::json;

use super::{LIMIT, ModuleFixture};

const ID: &str = "fixture.parity";

type Check = Result<(), &'static str>;

fn wait(app: &mut Headless, selector: &'static str) -> Check {
    app.wait_for_within(selector, LIMIT).map_err(|_| selector)
}

fn press(app: &mut Headless, selector: &'static str) -> Check {
    wait(app, selector)?;
    app.press(selector).map_err(|_| selector)
}

fn install(app: &mut Headless, root: &Path, peer: &ModuleFixture) -> Check {
    let package = json!({
        "entrypoint": "peer",
        "protocol": {"major": 1, "minor": 0}, "features": [], "required_features": [],
        "manifest": {
            "id": ID, "name": "Parity", "version": "1.0.0", "api_version": API_VERSION,
            "capabilities": [{"kind": "settings"}],
            "contributions": {
                "agent_providers": ["parity"], "issue_sources": ["board"], "step_types": ["check"],
                "settings_pane": true,
                "commands": [{"id": "report", "title": "Show report", "shortcut": "mod+shift+x"}],
                "menu_items": [{"menu": "view", "command": "report"}],
                "toolbar_items": [{"id": "show", "title": "Report",
                                   "action": {"kind": "command", "command": "report"}}],
                "statusbar_items": [{"id": "show", "text": "Report", "command": "report"}],
                "views": [{"id": "project", "title": "Project report"},
                          {"id": "run", "title": "Run report"},
                          {"id": "step", "title": "Step report"}],
                "sidebar_sections": [{"view": "project"}],
                "run_tabs": [{"view": "run", "when": "has_run"}],
                "inspector_panels": [{"view": "step", "step_kinds": ["shell_command"]}],
                "definitions": {"agents": ["writer"], "skills": ["brief"],
                                "composites": ["report"], "workflows": ["summary"]}
            }
        }
    });
    let source = root.join(ID);
    fs::create_dir(&source)
        .and_then(|()| fs::write(source.join("module.json"), package.to_string()))
        .map_err(|_| "create contribution fixture")?;
    peer.install(&source.join("peer"))?;

    app.press_key("mod+,").map_err(|_| "open Settings")?;
    press(app, "id:prefs-tab-modules")?;
    app.on_open_dialog(vec![source.join("module.json")])
        .map_err(|_| "pick folder")?;
    press(app, "id:prefs-module-install")?;
    let approve = "id:prefs-module-fixture-parity-approve";
    wait(app, approve)?;
    if root.join("modules/parity.log").exists() {
        return Err("launched before approval");
    }
    app.press(approve).map_err(|_| approve)?;

    // With focus in a text field, the application menu handles the shortcut.
    let field = "id:prefs-module-fixture-parity-setting-title";
    wait(app, field)?;
    app.type_text(field, "Daily").map_err(|_| field)?;
    app.press_key("mod+shift+x").map_err(|_| "View menu")?;
    wait(app, "report from menu")?;
    press(app, "id:prefs-module-fixture-parity-setting-title-save")?;

    press(app, "id:prefs-tab-providers")?;
    press(app, "role:button[Add Account]")?;
    press(app, "role:menuitem[Add Reporter]")?;
    wait(app, "id:prefs-parity-module-install")?;
    wait(app, r"text:/4\.2\.0/")?;
    app.press_window_close("preferences")
        .map_err(|_| "close Settings")
}

fn window(app: &mut Headless) -> Check {
    press(app, "id:module-toolbar-fixture-parity-show")?;
    wait(app, "report from toolbar")?;
    press(app, "id:module-status-fixture-parity-show")?;
    wait(app, "report from status_bar")?;
    app.press_key("mod+k").map_err(|_| "command palette")?;
    // The palette only mounts rows near the viewport. Reach the
    // command by name even when the run actions fill the first page.
    wait(app, "label:Search commands")?;
    app.type_text("label:Search commands", "Show report")
        .map_err(|_| "find module command")?;
    press(
        app,
        "id:palette-module-fixture-parity-fixture-parity-report",
    )?;
    wait(app, "report from palette")?;

    // Inspect the one saved shell run. The peer sees the real project and selected step.
    press(app, "id:sidebar-workflows-1")?;
    press(app, "id:wfo-row-self-host")?;
    press(app, "id:wfo-recent-run-1")?;
    wait(
        app,
        "id:module-sidebar-fixture-parity-project-badge >> text:Parity",
    )?;
    wait(app, "project for fixture")?;
    wait(
        app,
        "id:module-view-fixture-parity-step >> text:step for fixture on shell_command",
    )?;
    press(app, "id:wf-tab-module-fixture-parity-run")?;
    wait(
        app,
        "id:module-view-fixture-parity-run >> text:run for fixture on shell_command",
    )
}

fn catalog(app: &mut Headless) -> Check {
    // Validation follows summary → report → writer + brief across all four definition kinds.
    press(app, "id:sidebar-workflows-1")?;
    wait(app, "id:wfo-row-summary-origin >> text:Module · Parity")?;
    press(app, "id:wfo-row-summary")?;
    press(app, "id:wfo-inspector-edit")?;
    wait(app, "id:wfe-add-composite/fixture.parity/report")?;
    wait(app, "id:wfe-add-module/fixture.parity/check")?;
    press(app, "id:wfe-header-validate")?;
    wait(app, "text:/^0 errors/")?;
    press(app, "id:wfe-header-back")?;

    press(app, "id:sidebar-chats-1")?;
    press(app, "id:chat-new-btn")?;
    press(app, "id:chat-new-provider-parity")?;
    press(app, "id:chat-new-model")?;
    press(app, "role:option[Local reporter]")?;
    press(app, "id:chat-new-agent")?;
    press(app, "role:option[Report writer (Module · Parity)]")
}

fn issues(app: &mut Headless) -> Check {
    app.press_key("mod+shift+,")
        .map_err(|_| "project settings")?;
    press(app, "id:ps-tab-issues-intake")?;
    press(app, "id:ps-source-add-board")?;
    // An unassigned intake puts the issue in the queue without launching another run.
    press(app, "id:ps-add-rule-btn")?;
    press(app, "id:ps-new-rule-workflow")?;
    press(app, "role:option[Unassigned]")?;
    press(app, "id:ps-rule-save")?;
    wait(app, "matches all")?;
    press(app, "id:ps-source-sync-btn-board")?;
    wait(
        app,
        "id:ps-source-status-board >> text:/Connected · 1 open issue/",
    )?;
    press(app, "id:sidebar-work-queue-1")?;
    wait(app, "id:wq-card-board-issue-7 >> text:Write report")
}

pub(super) fn verify(
    app: &mut Headless,
    host: &ModuleHost,
    root: &Path,
    peer: &ModuleFixture,
) -> Check {
    install(app, root, peer)?;
    window(app)?;
    catalog(app)?;
    issues(app)?;
    let settings = host.module_settings(ID).map_err(|_| "read settings")?;
    if settings.get("title") != Some(&json!("Daily")) {
        return Err("unsaved module settings");
    }
    // Exercise the registered handler without adding a second run to the shell check.
    let request = StepRunRequest::new("check", root.join("projects/fixture"))
        .with_project(Some(1), "fixture");
    let outcome = host
        .run_step(
            "fixture.parity/check",
            request,
            &|_| {},
            &CancelToken::new(),
        )
        .map_err(|_| "execute module step")?;
    if outcome != StepExecOutcome::succeeded("Checked fixture") {
        return Err("module step outcome");
    }
    Ok(())
}

/// Each deliberate action must reach the same peer exactly once. Quit can
/// also send SIGTERM, so a final shutdown acknowledgement is optional.
pub(super) fn check_effects(root: &Path) -> Check {
    let trace = fs::read_to_string(root.join("modules/parity.log"))
        .map_err(|_| "read contribution history")?;
    let mut events = trace.lines().map(|line| line.split_once(' '));
    let Some(Some(("start", pid))) = events.next() else {
        return Err("missing contribution start");
    };
    if !pid.parse::<u32>().is_ok_and(|id| id > 0) {
        return Err("invalid contribution pid");
    }
    for event in ["init", "menu", "toolbar", "status_bar", "palette", "step"] {
        if events.next() != Some(Some((event, pid))) {
            return Err("unexpected contribution starts or effects");
        }
    }
    if let Some(next) = events.next()
        && (next != Some(("stop", pid)) || events.next().is_some())
    {
        return Err("repeated contribution effect");
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn one_registered_peer_must_receive_each_effect_exactly_once() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("modules")).unwrap();
    let log = root.path().join("modules/parity.log");
    let valid = "start 42\ninit 42\nmenu 42\ntoolbar 42\nstatus_bar 42\npalette 42\nstep 42\n";
    for stop in ["", "stop 42\n"] {
        fs::write(&log, format!("{valid}{stop}")).unwrap();
        check_effects(root.path()).unwrap();
    }
    for invalid in [
        format!("start 42\n{valid}"),
        valid.replace("42", "0"),
        valid.replace("menu 42", "menu 42\nmenu 42"),
        valid.replace("toolbar 42\n", ""),
        valid.replace("palette 42", "palette 43"),
        format!("{valid}step 42\n"),
    ] {
        fs::write(&log, &invalid).unwrap();
        assert!(check_effects(root.path()).is_err(), "{invalid}");
    }
}
