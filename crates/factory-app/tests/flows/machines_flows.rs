//! Headless Native Shell UI tests for everything behind the `machines` build flag.
//!
//! Build flags are process-wide, so every test here turns the flag on first. Tests elsewhere need it
//! off, and get that because nextest runs each test in a process of its own.

use factory_flags::Flag;
use std::time::Duration;
use tempfile::TempDir;

#[allow(unused_imports)]
use crate::common::*;

const DEMO_FLEET_SUBTITLE: &str = "5 machines · 10 sessions · Bruk 0.9.0 (data schema 7) · 1 core update suggested · 1 machine needs a newer Bruk";

fn sheet_closed(app: &mut App) {
    app.wait_for_gone("role:dialog", Duration::from_secs(2))
        .unwrap();
}

#[test]
fn machine_sheets_trap_and_restore_focus_and_keep_unsubmitted_edits() {
    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.press("Machines").unwrap();
    app.tab_to("id:machines-header-update-cores");
    app.press_key("enter").unwrap();
    app.wait_for("role:dialog[Update Bruk Cores]").unwrap();
    app.press_key("escape").unwrap();
    sheet_closed(&mut app);
    app.wait_for(DEMO_FLEET_SUBTITLE).unwrap();

    // Focus returns to the invoking toolbar button. Right reaches Add.
    app.press_key("right").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("role:dialog[Add SSH Machine] >> id:machines-add-name")
        .unwrap();
    // From Close, Shift-Tab wraps to Connect Machine without leaving the dialog.
    app.press_key("shift+tab").unwrap();
    app.press_key("space").unwrap();
    app.wait_for("role:alert[machine name cannot be empty]")
        .unwrap();
    app.type_text("id:machines-add-name", "retained-draft")
        .unwrap();
    app.press("id:machines-add-submit").unwrap();
    app.wait_for("role:alert[SSH target cannot be empty]")
        .unwrap();
    app.type_text("id:machines-add-ssh", "draft@machine")
        .unwrap();
    app.press_key("escape").unwrap();
    sheet_closed(&mut app);
    app.wait_for(DEMO_FLEET_SUBTITLE).unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("role:dialog[Add SSH Machine]").unwrap();
    assert_eq!(
        app.screen().input_text("id:machines-add-name").unwrap(),
        Some("retained-draft")
    );
    // The backdrop is deliberately absent from the accessibility tree.
    // Find the pressable covering the left edge of the dialog.
    let backdrop = app
        .screen()
        .layout_nodes()
        .into_iter()
        .find(|node| {
            let selector = format!("role:dialog >> view:{}", node.id);
            node.bounds.origin.x.0 == 0.0
                && node.bounds.size.width.0 > 520.0
                && app.screen().press_target(&selector) == Ok(Some(node.id))
        })
        .expect("full-width sheet backdrop");
    app.press_at(
        &format!("view:{}", backdrop.id),
        nsh_core::geometry::point(nsh_core::prelude::px(32.), nsh_core::prelude::px(88.)),
    )
    .unwrap();
    sheet_closed(&mut app);
    app.press("id:machines-header-add").unwrap();
    app.wait_for("role:dialog[Add SSH Machine]").unwrap();
    assert_eq!(
        app.screen().input_text("id:machines-add-name").unwrap(),
        Some("retained-draft")
    );
    app.press("id:machines-add-close").unwrap();
    sheet_closed(&mut app);
    assert!(
        !app.screen()
            .matches("id:machine-card-retained-draft")
            .unwrap()
    );
}

#[test]
fn removing_a_remote_machine_needs_explicit_confirmation() {
    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.press("Machines").unwrap();
    app.press("id:machine-card-mini-lab").unwrap();
    app.tab_to("id:machine-settings-toggle");
    app.press_key("enter").unwrap();
    app.wait_for("role:dialog[Machine settings]").unwrap();
    let alert = app.open_alert("id:machine-settings-remove");
    assert_eq!(alert.title.as_deref(), Some("Remove mini-lab?"));
    app.choose_alert("Cancel");
    app.wait_for("id:machine-card-mini-lab").unwrap();
    app.open_alert("id:machine-settings-remove");
    app.choose_alert("Remove Machine");
    sheet_closed(&mut app);
    app.wait_for("Removed machine 'mini-lab'").unwrap();
    assert!(!app.screen().matches("id:machine-card-mini-lab").unwrap());
    assert!(
        app.screen()
            .selected("id:machine-card-build-box-01")
            .unwrap()
    );
    app.press_key("enter").unwrap();
    app.wait_for("role:dialog[Machine settings]").unwrap();
}

#[test]
fn machines_view_reconnects_a_disconnected_machine() {
    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    // Navigate to Machines and verify the fleet header and reconnect flow.
    app.press("Machines").unwrap();
    app.wait_for(DEMO_FLEET_SUBTITLE).unwrap();
    app.press("id:machine-card-win-ci-02").unwrap();
    app.wait_for("Windows 11 24H2").unwrap();
    app.press("id:machine-action-connection").unwrap();
    app.wait_for("Caught up just now").unwrap();
    assert!(app.screen().selected("id:machine-card-win-ci-02").unwrap());
}

#[test]
fn window_menu_shortcut_opens_machines() {
    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    app.press_key("alt+mod+m").unwrap();
    app.wait_for(DEMO_FLEET_SUBTITLE).unwrap();

    app.press_key("mod+shift+d").unwrap();
    app.wait_for("Work items processed").unwrap();
}

#[test]
fn project_settings_offer_a_preferred_runner() {
    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    app.press_key("mod+shift+,").unwrap();
    app.wait_for("api-gateway · Issues & intake").unwrap();
    app.press("id:ps-tab-agents-limits").unwrap();
    app.wait_for("Sandbox & runners").unwrap();
    assert!(app.screen().shows("Preferred runner"));
    assert!(app.screen().shows("Mac Studio"));
    assert!(app.screen().shows("Linux builder"));
}

#[test]
fn preferences_tab_strip_and_landing_picker_offer_machines() {
    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-machines").unwrap();
    app.press("id:prefs-tab-machines").unwrap();
    app.wait_for("Ubuntu 24.04.1 LTS").unwrap();
    assert!(app.screen().shows("Test Connection"));

    let list = "role:tablist[Configured machines]";
    assert_eq!(
        app.screen().count(&format!("{list} >> role:tab")).unwrap(),
        5
    );
    let build = "role:tab[build-box-01]";
    let local = "role:tab[This Mac]";
    let add = "id:prefs-machine-add";
    assert!(app.screen().selected(build).unwrap());
    let first_id = app.screen().id(build).unwrap();
    app.tab_to("id:prefs-tab-machines");
    app.assert_focus_after("tab", build);
    app.assert_focus_after("up", local);
    assert!(app.screen().selected(local).unwrap());
    app.wait_for("Darwin 25.1.0").unwrap();
    app.assert_focus_after("tab", add);
    app.assert_focus_after("shift+tab", local);
    app.assert_focus_after("down", build);
    app.wait_for("Ubuntu 24.04.1 LTS").unwrap();
    assert_eq!(app.screen().id(build).unwrap(), first_id);
    app.assert_focus_after("shift+tab", "id:prefs-tab-machines");
    assert!(!app.screen().matches("id:prefs-new-machine-name").unwrap());
    assert!(app.pending_dialog().is_none());
    app.press("id:prefs-tab-general").unwrap();
    app.wait_for("Default landing view").unwrap();
    assert!(app.screen().shows("Machines"));
}

#[test]
fn fresh_launch_without_demo_mode_shows_empty_machines_states() {
    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));

    assert!(app.screen().matches("id:dashboard-empty-machines").unwrap());

    // Machines shows an empty fleet state with an Add Machine call to action.
    assert!(
        app.screen()
            .matches("role:button[Machines, 0 registered]")
            .unwrap()
    );
    assert!(!app.screen().shows("0 registered"));
    app.press_key("alt+mod+m").unwrap();
    app.wait_for("No machines configured · Bruk 0.9.0 (data schema 7)")
        .unwrap();
    assert!(app.screen().shows("No machines configured"));
    assert!(app.screen().shows("No machines yet"));
    assert!(!app.screen().shows("build-box-01"));
    assert!(!app.screen().matches("role:tablist[Machines]").unwrap());
    app.tab_to("id:machines-empty-add");

    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-surface").unwrap();
    app.press("id:prefs-tab-machines").unwrap();
    app.wait_for("No machines configured").unwrap();
    assert!(
        !app.screen()
            .matches("role:tablist[Configured machines]")
            .unwrap()
    );
    app.tab_to("id:prefs-tab-machines");
    app.assert_focus_after("tab", "id:prefs-machine-add");
    assert!(!app.screen().shows("Ubuntu 24.04.1 LTS"));
}

#[test]
fn machines_page_renders_reference_layout_and_interactive_flows() {
    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    let mut app = start_with_demo_db(db_path);

    // Navigate to Machines from the sidebar.
    assert!(
        app.screen()
            .matches("role:button[Machines, 5 registered]")
            .unwrap()
    );
    app.press("Machines").unwrap();
    app.wait_for("5 machines · 10 sessions · Bruk 0.9.0 (data schema 7) · 1 core update suggested · 1 machine needs a newer Bruk")
        .unwrap();

    // Verify top header buttons.
    assert!(app.screen().shows("Update Cores..."));
    assert!(app.screen().shows("Add Machine..."));

    // Verify all 5 machines and compatibility pills in the left list pane.
    assert!(app.screen().shows("This Mac"));
    assert!(app.screen().shows("macOS 26.1 · arm64"));
    assert!(app.screen().shows("3 sessions"));
    assert!(app.screen().shows("build-box-01"));
    assert!(app.screen().shows("Ubuntu 24.04 · x86_64"));
    assert!(app.screen().shows("Caught up 2 min ago"));
    assert!(app.screen().shows("4 sessions"));
    assert!(app.screen().shows("win-ci-02"));
    assert!(app.screen().shows("Windows 11 24H2 · x86_64"));
    assert!(app.screen().shows("Last seen 3 h ago"));
    assert!(app.screen().shows("Core update suggested"));
    assert!(app.screen().shows("gpu-01"));
    assert!(app.screen().shows("Fedora 41 · x86_64"));
    assert!(app.screen().shows("Not syncing"));
    assert!(app.screen().shows("Needs a newer Bruk"));
    assert!(app.screen().shows("mini-lab"));
    assert!(app.screen().shows("Unreachable"));
    assert!(app.screen().shows("Since Sunday"));
    assert!(
        app.screen()
            .shows("Machines connect over SSH with a key. Sessions keep running on a machine when Bruk disconnects, and catch up when it reconnects. On every connection Bruk and the core compare data schemas; version numbers only matter when the schema differs.")
    );

    // Verify default selected build-box-01 detail pane matches 21 Machines.png.
    assert!(app.screen().shows("Open in Terminal"));
    assert!(app.screen().shows("Disconnect"));
    assert!(
        app.screen()
            .shows("Reconnected 2 minutes ago and caught up")
    );
    assert!(
        app.screen()
            .shows("While Bruk was away, the 4 sessions here produced 318 events: 3 steps finished, one loop ran out of attempts, and 2 new requests are in the Inbox.")
    );
    assert!(app.screen().shows("Show What Changed"));
    assert!(app.screen().shows("Ubuntu 24.04.1 LTS"));
    assert!(app.screen().shows("x86_64 · 16 cores · 64 GB"));
    assert!(app.screen().shows("10.0.4.21:22"));
    assert!(app.screen().shows("fd00::4:21"));
    assert!(app.screen().shows("bruk@build-box-01"));
    assert!(app.screen().shows("ED25519 · SHA256:q3Ff…8k…"));
    assert!(app.screen().shows("0.8.5 · schema 7"));
    assert!(app.screen().shows("Same schema · in sync"));
    assert!(app.screen().shows("Live again after catching up"));
    assert!(app.screen().shows("#44"));
    assert!(app.screen().shows("api-gateway › Dependency upgrade"));
    assert!(app.screen().shows("Needs you · permission"));
    assert!(app.screen().shows("#12"));
    assert!(app.screen().shows("marketing-site › Docs refresh"));
    assert!(app.screen().shows("Needs you · question"));
    assert!(app.screen().shows("#7"));
    assert!(app.screen().shows("mobile-app › Dependency upgrade"));
    assert!(app.screen().shows("Out of attempts"));
    assert!(app.screen().shows("#45"));
    assert!(app.screen().shows("api-gateway › Fix issue"));
    assert!(app.screen().shows("Step 1 of 6"));
    assert!(app.screen().shows("Machine settings..."));
    assert!(
        app.screen()
            .shows("Projects that can run here: api-gateway, marketing-site, mobile-app")
    );

    app.wait_for("role:table[Sessions on build-box-01]")
        .unwrap();
    app.wait_for("role:columnheader[Run]").unwrap();
    // Expand and collapse "Show What Changed" in the catch-up banner.
    app.tab_to("id:machine-banner-show-changes");
    app.press_key("space").unwrap();
    assert_eq!(
        app.screen()
            .accessibility_state("id:machine-banner-show-changes")
            .unwrap()
            .expanded,
        Some(true)
    );
    app.wait_for("Hide Changes").unwrap();
    assert!(app.screen().shows(
        "#44 api-gateway › Dependency upgrade — paused for permission in Inbox (214 events)"
    ));
    app.press_key("enter").unwrap();
    app.wait_for("Show What Changed").unwrap();

    // Open Machine settings and toggle project access on build-box-01.
    app.press("id:machine-settings-toggle").unwrap();
    app.wait_for("Allowed projects").unwrap();
    let project = "id:machine-settings-projects >> role:checkbox[mobile-app]";
    let checked = |app: &App| app.screen().accessibility_state(project).unwrap().checked;
    assert_eq!(checked(&app), Some(nsh_core::Checked::True));
    app.tab_to(project);
    app.press_key("space").unwrap();
    app.wait_for("Projects that can run here: api-gateway, marketing-site")
        .unwrap();
    assert_eq!(checked(&app), Some(nsh_core::Checked::False));
    app.press_key("space").unwrap();
    app.wait_for("Projects that can run here: api-gateway, marketing-site, mobile-app")
        .unwrap();

    app.press_key("escape").unwrap();
    sheet_closed(&mut app);

    // Switch to gpu-01 and mini-lab to verify contextual banners and empty session table.
    app.press("id:machine-card-gpu-01").unwrap();
    app.wait_for("Core 1.0.0 uses data schema 8, which needs a newer Bruk")
        .unwrap();
    assert!(app.screen().shows("Fedora 41 Workstation"));

    app.press("id:machine-card-mini-lab").unwrap();
    app.wait_for("No active sessions on mini-lab.").unwrap();
    assert!(app.screen().shows("Test Connection"));

    // Open Update Cores sheet and update all suggested cores (clears win-ci-02 warning).
    app.press("id:machines-header-update-cores").unwrap();
    app.wait_for("Update Bruk Cores").unwrap();
    app.press("id:machines-update-all-cores").unwrap();
    sheet_closed(&mut app);
    app.wait_for(
        "5 machines · 10 sessions · Bruk 0.9.0 (data schema 7) · 1 machine needs a newer Bruk",
    )
    .unwrap();

    // Open Add Machine sheet and connect a new remote SSH host.
    use nsh_core::prelude::{Size, px};
    app.set_viewport(Size::new(px(960.0), px(640.0))).unwrap();
    app.press("id:machines-header-add").unwrap();
    app.wait_for("Add SSH Machine").unwrap();
    app.type_text("id:machines-add-name", "ci-arm-03").unwrap();
    app.type_text("id:machines-add-ssh", "bruk@ci-arm-03")
        .unwrap();
    app.type_text("id:machines-add-address", "10.0.4.60:22")
        .unwrap();
    app.press("id:machines-add-submit").unwrap();
    sheet_closed(&mut app);
    app.wait_for("Added machine 'ci-arm-03' over SSH").unwrap();
    assert!(app.screen().shows(
        "6 machines · 10 sessions · Bruk 0.9.0 (data schema 7) · 1 machine needs a newer Bruk"
    ));
    assert!(app.screen().shows("bruk@ci-arm-03"));
    let added = "id:machine-card-ci-arm-03";
    assert!(app.screen().selected(added).unwrap());
    Layout::of(app.screen()).assert_inside(added, "id:machines-list-pane");
    app.set_viewport(Size::new(px(1280.0), px(800.0))).unwrap();

    // Select build-box-01 and click Open on session #45 to jump to the live WorkflowRun view.
    app.press("id:machine-card-build-box-01").unwrap();
    app.wait_for("id:machine-session-open-45").unwrap();
    app.press("id:machine-session-open-45").unwrap();
    app.wait_for("Edit Workflow").unwrap();
    assert!(app.screen().shows("api-gateway · Run #45"));
}

#[test]
fn preferences_machines_tab_renders_reference_mockup_and_interactive_flows() {
    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    let mut app = start_with_demo_db(db_path);

    // Open Preferences via shortcut (⌘,) and navigate to the Machines tab.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-machines").unwrap();
    app.press("id:prefs-tab-machines").unwrap();
    app.wait_for("Ubuntu 24.04.1 LTS").unwrap();

    // Verify left rail machines list and Add Machine button match 22 PreferencesMachines.png.
    assert!(app.screen().shows("This Mac"));
    assert!(app.screen().shows("macOS 26.1 · arm64"));
    assert!(app.screen().shows("build-box-01"));
    assert!(app.screen().shows("Ubuntu 24.04 · x86_64"));
    assert!(app.screen().shows("win-ci-02"));
    assert!(app.screen().shows("Windows 11 · x86_64"));
    assert!(app.screen().shows("gpu-01"));
    assert!(app.screen().shows("Fedora 41 · x86_64"));
    assert!(app.screen().shows("mini-lab"));
    assert!(app.screen().shows("macOS 15.6 · arm64"));
    assert!(app.screen().shows("Add Machine..."));

    // Verify default selected build-box-01 detail header and all 6 sections.
    assert!(app.screen().shows("Connected"));
    assert!(app.screen().shows("Test Connection"));

    // System card
    assert!(app.screen().shows("System"));
    assert!(app.screen().shows("Operating system"));
    assert!(app.screen().shows("Ubuntu 24.04.1 LTS"));
    assert!(app.screen().shows("Kernel"));
    assert!(app.screen().shows("Linux 6.8.0-48"));
    assert!(app.screen().shows("Architecture"));
    assert!(app.screen().shows("x86_64"));
    assert!(app.screen().shows("Hardware"));
    assert!(app.screen().shows("16 cores · 64 GB memory"));
    assert!(app.screen().shows("Hostname"));

    // Access card
    assert!(app.screen().shows("Access"));
    assert!(app.screen().shows("10.0.4.21"));
    assert!(app.screen().shows("fd00::4:21"));
    assert!(app.screen().shows("22"));
    assert!(app.screen().shows("bruk"));
    assert!(app.screen().shows("None"));
    assert!(
        app.screen()
            .shows("ED25519 SHA256:Y7nR…2fKa · trusted Nov 3")
    );

    // SSH key card
    assert!(app.screen().shows("SSH key"));
    assert!(app.screen().shows("bruk-build · ED25519"));
    assert!(app.screen().shows("SHA256:q3Ff…8kPw"));
    assert!(app.screen().shows("SSH agent (macOS Keychain)"));
    assert!(
        app.screen()
            .shows("Bruk only connects with SSH keys. Password sign-in is not supported.")
    );

    // Bruk core card
    assert!(app.screen().shows("Bruk core"));
    assert!(app.screen().shows("0.8.5"));
    assert!(app.screen().shows("7 · same as this app · in sync"));
    assert!(app.screen().shows("Check Now"));
    assert!(app.screen().shows("/home/bruk/.bruk/core"));
    assert!(
        app.screen()
            .shows("Suggest when its schema is behind · ask first")
    );
    assert!(app.screen().shows(
        "Versions only matter when the data schema differs. Bruk and the core compare schemas on every connection."
    ));

    // Agents on this machine card
    assert!(app.screen().shows("Agents on this machine"));
    assert!(
        app.screen()
            .shows("/usr/local/bin/claude · isolated config · signed in inside Bruk")
    );
    assert!(
        app.screen()
            .shows("/home/bruk/.local/bin/codex · isolated config · signed in inside Bruk")
    );
    assert!(
        !app.screen()
            .matches("id:prefs-machine-detail >> text:OpenRouter")
            .unwrap()
    );

    // Work card and bottom Remove Machine action
    assert!(app.screen().shows("Work"));
    assert!(app.screen().shows("/home/bruk/work"));
    assert!(app.screen().shows("Sessions at once"));
    assert!(app.screen().shows("4"));
    assert!(
        app.screen()
            .shows("api-gateway, marketing-site, mobile-app")
    );
    assert!(app.screen().shows("Remove Machine..."));

    // Interactive flows on build-box-01:
    // 1. Test Connection & Check Now
    app.press("id:prefs-machine-test-connection").unwrap();
    app.wait_for("SSH connected to bruk@10.0.4.21 (14 ms) · Bruk core 0.8.5 (schema 7).")
        .unwrap();

    app.press("id:prefs-machine-check-core").unwrap();
    app.wait_for("Core 0.8.5 on build-box-01 matches data schema 7 — no update needed.")
        .unwrap();

    // 2. Show/Hide Host key
    app.press("id:prefs-machine-show-host-key").unwrap();
    app.wait_for("Trusted host key · ED25519 · SHA256:Y7nR…2fKa · verified Nov 3")
        .unwrap();
    app.press("id:prefs-machine-show-host-key").unwrap();

    // 3. Add a Jump host
    app.press("id:prefs-machine-edit-jump-host").unwrap();
    app.wait_for("id:prefs-inline-input").unwrap();
    app.type_text("id:prefs-inline-input", "bastion.prod.internal")
        .unwrap();
    app.press("role:button[Save Jump Host]").unwrap();
    app.wait_for("bastion.prod.internal").unwrap();

    // 4. Change SSH user
    app.press("id:prefs-machine-change-user").unwrap();
    app.clear("id:prefs-inline-input").unwrap();
    app.type_text("id:prefs-inline-input", "runner").unwrap();
    app.press("role:button[Save User]").unwrap();
    app.wait_for("Updated SSH user to 'runner'.").unwrap();

    // 5. Switch SSH key via preset
    app.press("id:prefs-machine-change-ssh-key").unwrap();
    let key = "id:prefs-machine-ssh-preset";
    app.press(key).unwrap();
    app.press_key("end").unwrap();
    app.press_key("escape").unwrap();
    assert!(app.screen().matches("id:prefs-inline-input").unwrap());
    app.press(key).unwrap();
    app.press("role:option[bruk-deploy · ED25519]").unwrap();
    app.wait_for("bruk-deploy · ED25519").unwrap();

    // 6. Change Core updates policy
    app.press("id:prefs-machine-change-core-updates").unwrap();
    app.wait_for("id:prefs-machine-core-policy-auto").unwrap();
    app.press("id:prefs-machine-core-policy-auto").unwrap();
    app.wait_for("Update automatically when its schema is behind")
        .unwrap();

    // 7. Sign out and sign back into Claude Code on this machine
    app.open_alert("id:prefs-machine-claude-auth");
    app.choose_alert("Sign Out");
    app.wait_for("/usr/local/bin/claude · isolated config · not signed in")
        .unwrap();
    app.press("id:prefs-machine-claude-auth").unwrap();
    app.wait_for("/usr/local/bin/claude · isolated config · signed in inside Bruk")
        .unwrap();

    // 8. Change Sessions at once and edit Projects
    app.press("id:prefs-machine-change-sessions").unwrap();
    let limit = "role:spinbutton[Maximum sessions]";
    app.wait_for(limit).unwrap();
    let original = app.screen().input_text(limit).unwrap().unwrap().to_owned();
    app.clear(limit).unwrap();
    app.type_text(limit, "33").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("role:alert").unwrap();
    assert!(
        app.screen()
            .shows("sessions at once must be a number between 1 and 32")
    );
    assert_eq!(app.screen().input_text(limit).unwrap(), Some("33"));
    app.press("role:button[Cancel]").unwrap();
    app.press("id:prefs-machine-change-sessions").unwrap();
    assert_eq!(
        app.screen().input_text(limit).unwrap(),
        Some(original.as_str())
    );
    app.clear(limit).unwrap();
    app.type_text(limit, "6").unwrap();
    app.press("role:button[Save Limit]").unwrap();
    app.wait_for("Sessions at once set to 6.").unwrap();

    app.press("id:prefs-machine-edit-projects").unwrap();
    let project = "role:checkbox[Allow project mobile-app]";
    app.wait_for(project).unwrap();
    app.tab_to(project);
    assert_eq!(
        app.screen().accessibility_state(project).unwrap().checked,
        Some(nsh_core::Checked::True)
    );
    app.press_key("space").unwrap();
    assert_eq!(
        app.screen().accessibility_state(project).unwrap().checked,
        Some(nsh_core::Checked::False)
    );
    app.wait_for("api-gateway, marketing-site").unwrap();

    // 9. Switch to another machine (gpu-01 & This Mac)
    app.press("id:prefs-machine-item-gpu-01").unwrap();
    app.wait_for("Fedora 41 Workstation").unwrap();
    assert!(
        app.screen()
            .shows("8 · ahead of this app (7) · not syncing")
    );

    app.press("id:prefs-machine-item-this-mac").unwrap();
    app.wait_for("Darwin 25.1.0").unwrap();
    assert!(
        app.screen()
            .shows("This Mac is the local machine and cannot be removed.")
    );

    // 10. Add a new machine and then remove it
    app.press("id:prefs-machine-add").unwrap();
    app.wait_for("id:prefs-new-machine-name").unwrap();
    app.type_text("id:prefs-new-machine-name", "staging-arm-01")
        .unwrap();
    app.type_text("id:prefs-new-machine-ipv4", "10.0.4.88")
        .unwrap();
    app.press("id:prefs-new-machine-submit").unwrap();
    app.wait_for("Added machine 'staging-arm-01'.").unwrap();
    assert!(app.screen().shows("10.0.4.88"));

    app.open_alert("id:prefs-machine-remove");
    app.choose_alert("Remove Machine");
    app.wait_for("Removed machine 'staging-arm-01'.").unwrap();
    assert!(app.screen().selected("role:tab[build-box-01]").unwrap());
    app.assert_focus_after("shift+tab", "role:tab[build-box-01]");
}

/// In a window 960 points wide, the Machines header cuts its long fleet line with an ellipsis, so
/// Update Cores... and Add Machine... stay whole and in the window (BRUK-237).
#[test]
fn a_long_fleet_line_leaves_the_machines_header_controls_in_a_narrow_window() {
    use nsh_core::{
        EllipsizeMode,
        prelude::{Size, px},
    };

    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.press("Machines").unwrap();
    app.wait_for(DEMO_FLEET_SUBTITLE).unwrap();
    app.set_viewport(Size::new(px(960.0), px(920.0))).unwrap();
    let layout = Layout::of(app.screen());

    let header = "id:app-header";
    assert_eq!(layout.edges(header).right, 960.0);
    layout.assert_one_line("id:app-header-title");
    layout.assert_truncated("id:app-header-subtitle", EllipsizeMode::Tail);
    layout.assert_inside("id:app-header-subtitle", header);
    for (control, label) in [
        ("id:machines-header-update-cores", "Update Cores..."),
        ("id:machines-header-add", "Add Machine..."),
    ] {
        layout.assert_inside(control, header);
        layout.assert_one_line(&format!("{control} >> text:{label}"));
    }
    assert!(
        layout.edges("id:app-header-subtitle").right
            <= layout.edges("id:machines-header-update-cores").left
    );
}

// ---- Long text on the Machines screen (BRUK-242) -------------------------------------------------

/// A machine name of 40 characters, too long for its card in the list and for the detail header.
const LONG_MACHINE_NAME: &str = "build-mac-mini-02.engineering.example.io";
/// An SSH target and an address too long for their metric cards, with no place to break.
const LONG_SSH_TARGET: &str = "deploy@build-mac-mini-02.engineering.example.io";
const LONG_ADDRESS: &str = "build-mac-mini-02.engineering.example.io:22";

/// A machine added with a 40-character name and a long SSH target and address keeps them inside
/// the Machines screen in a window 1280 points wide: its name is cut with an ellipsis in its list
/// card, beside its session count, and in the detail header, beside its status pill, Open in
/// Terminal and Disconnect, which all stay whole; its address and SSH target are cut in their
/// middle in their metric cards. A demo machine's short name and address keep to one line, uncut
/// (BRUK-242).
#[test]
fn a_long_machine_name_and_ssh_target_stay_inside_the_machines_screen() {
    use nsh_core::{
        EllipsizeMode,
        prelude::{Size, px},
    };

    assert_eq!(LONG_MACHINE_NAME.len(), 40);
    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.press("Machines").unwrap();
    app.wait_for(DEMO_FLEET_SUBTITLE).unwrap();
    app.set_viewport(Size::new(px(1280.0), px(920.0))).unwrap();

    // Short values keep to one line, uncut.
    {
        let layout = Layout::of(app.screen());
        let card = "id:machine-card-build-box-01";
        for text in ["name", "sessions", "status-detail", "core-version"] {
            let text = format!("{card}-{text}");
            layout.assert_one_line(&text);
            layout.assert_inside(&text, card);
        }
        layout.assert_one_line("id:machine-detail-name");
        layout.assert_one_line("id:machine-info-address-primary");
        layout.assert_one_line("id:machine-info-ssh-primary");
    }

    app.press("id:machines-header-add").unwrap();
    app.wait_for("Add SSH Machine").unwrap();
    app.type_text("id:machines-add-name", LONG_MACHINE_NAME)
        .unwrap();
    app.type_text("id:machines-add-ssh", LONG_SSH_TARGET)
        .unwrap();
    app.type_text("id:machines-add-address", LONG_ADDRESS)
        .unwrap();
    app.press("id:machines-add-submit").unwrap();
    app.wait_for(&format!("Added machine '{LONG_MACHINE_NAME}' over SSH"))
        .unwrap();
    let layout = Layout::of(app.screen());

    // In its list card the name is cut before the session count, which stays whole.
    let card = "id:machine-card-build-mac-mini-02-engineering-example-io";
    let (name, sessions) = (format!("{card}-name"), format!("{card}-sessions"));
    layout.assert_inside(card, "id:machines-list-pane");
    layout.assert_truncated(&name, EllipsizeMode::Tail);
    layout.assert_inside(&name, card);
    layout.assert_one_line(&sessions);
    layout.assert_inside(&sessions, card);
    assert!(layout.edges(&name).right <= layout.edges(&sessions).left);

    // In the detail header the name is cut before the status pill, and the pill and the buttons
    // stay whole inside the pane.
    let (pane, header) = ("id:machines-detail-pane", "id:machine-detail-header");
    layout.assert_inside(header, pane);
    layout.assert_truncated("id:machine-detail-name", EllipsizeMode::Tail);
    let status = "id:machine-detail-status";
    layout.assert_inside(status, header);
    layout.assert_one_line(&format!("{status} >> text:Connected"));
    assert!(layout.edges("id:machine-detail-name").right <= layout.edges(status).left);
    for (button, label) in [
        ("id:machine-action-terminal", "Open in Terminal"),
        ("id:machine-action-connection", "Disconnect"),
    ] {
        layout.assert_inside(button, header);
        layout.assert_one_line(&format!("{button} >> text:{label}"));
    }
    assert!(layout.edges(status).right <= layout.edges("id:machine-detail-actions").left);

    // The address and the SSH target are cut in their middle inside their metric cards.
    for (card, value) in [
        ("id:machine-info-address", LONG_ADDRESS),
        ("id:machine-info-ssh", LONG_SSH_TARGET),
    ] {
        let primary = format!("{card}-primary");
        assert!(
            app.screen()
                .matches(&format!("{card} >> {}", text_reading(value)))
                .unwrap()
        );
        layout.assert_truncated(&primary, EllipsizeMode::Middle);
        layout.assert_inside(&primary, card);
        layout.assert_inside(card, pane);
    }

    // The settings drawer's title keeps the name inside the drawer, beside its close button.
    app.press("id:machine-settings-toggle").unwrap();
    app.wait_for("Allowed projects").unwrap();
    let layout = Layout::of(app.screen());
    let drawer = "id:machine-settings-drawer";
    layout.assert_inside("id:machine-settings-title", drawer);
    layout.assert_inside("id:machine-settings-close", drawer);
    assert!(
        layout.edges("id:machine-settings-title").right
            <= layout.edges("id:machine-settings-close").left
    );
}

/// Ten projects, more than fit on one line of the settings drawer or the footer.
const MANY_PROJECTS: [&str; 10] = [
    "api-gateway",
    "billing-service",
    "checkout-web",
    "data-pipeline",
    "design-system",
    "identity-provider",
    "inventory-api",
    "marketing-site",
    "mobile-app",
    "notifications-worker",
];

/// A machine allowed to run ten projects shows every project's chip inside the settings drawer,
/// going on to more lines, and its footer's list of projects wraps beside Machine settings...,
/// which stays whole (BRUK-242).
#[test]
fn a_machine_allowed_to_run_many_projects_wraps_its_chips_and_footer_list() {
    use nsh_core::prelude::{Size, px};

    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    {
        let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
        for name in MANY_PROJECTS {
            let dir = temp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            db.register_project(name, &dir, "main", "").unwrap();
        }
    }
    let mut app = start_with_db(db_path);
    app.press_key("alt+mod+m").unwrap();
    app.wait_for("No machines yet").unwrap();
    app.set_viewport(Size::new(px(1280.0), px(920.0))).unwrap();

    // Add Machine allows every project.
    app.press("id:machines-header-add").unwrap();
    app.wait_for("Add SSH Machine").unwrap();
    app.type_text("id:machines-add-name", "build-box-02")
        .unwrap();
    app.type_text("id:machines-add-ssh", "bruk@build-box-02")
        .unwrap();
    app.press("id:machines-add-submit").unwrap();
    sheet_closed(&mut app);
    app.wait_for("Added machine 'build-box-02' over SSH")
        .unwrap();
    app.press("id:machine-settings-toggle").unwrap();
    app.wait_for("Allowed projects").unwrap();
    let layout = Layout::of(app.screen());

    // Every chip is inside the drawer, on more than one line.
    let drawer = "id:machine-settings-drawer";
    for project in MANY_PROJECTS {
        let chip = format!("id:machine-setting-project-{project}");
        layout.assert_inside(&chip, drawer);
        layout.assert_one_line(&format!("{chip} >> text:{project}"));
    }
    let (first, last) = (
        format!("id:machine-setting-project-{}", MANY_PROJECTS[0]),
        format!("id:machine-setting-project-{}", MANY_PROJECTS[9]),
    );
    assert!(layout.edges(&last).top >= layout.edges(&first).bottom);

    // The footer's list wraps beside Machine settings..., which stays whole and inside the pane.
    let (footer, projects) = ("id:machine-footer", "id:machine-footer-projects");
    assert!(app.screen().shows(&format!(
        "Projects that can run here: {}",
        MANY_PROJECTS.join(", ")
    )));
    layout.assert_wraps(projects);
    layout.assert_inside(projects, footer);
    layout.assert_inside(footer, "id:machines-detail-pane");
    let toggle = "id:machine-settings-toggle";
    layout.assert_inside(toggle, footer);
    layout.assert_one_line("id:machine-settings-toggle >> text:Machine settings...");
    assert!(layout.edges(toggle).right <= layout.edges(projects).left);
}

/// The catch-up banner's list of what changed wraps a long change beside its bullet inside the
/// banner in a window 1100 points wide, instead of running past its edge (BRUK-242).
#[test]
fn the_catch_up_banners_long_changes_wrap_inside_it() {
    use nsh_core::prelude::{Size, px};

    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.press("Machines").unwrap();
    app.wait_for(DEMO_FLEET_SUBTITLE).unwrap();
    app.press("id:machine-banner-show-changes").unwrap();
    app.wait_for("Hide Changes").unwrap();
    app.set_viewport(Size::new(px(1100.0), px(920.0))).unwrap();
    let layout = Layout::of(app.screen());

    let changes = "id:machine-catch-up-changes";
    layout.assert_inside(changes, "id:machines-detail-pane");
    for index in 0..4 {
        let change = format!("id:machine-catch-up-change-{index}");
        layout.assert_inside(&change, changes);
    }
    layout.assert_wraps("id:machine-catch-up-change-1");
}

// ---- Long text in Settings › Machines (BRUK-246) -------------------------------------------------

/// A machine name of 49 characters, too long for the detail header of Settings › Machines.
const LONG_PREFS_MACHINE_NAME: &str = "build-mac-mini-02.platform-engineering.example.io";
/// A jump host too long for its row beside Change..., with no place to break.
const LONG_JUMP_HOST: &str = "deploy@bastion-01.prod.us-east-1.compute.example.com";
/// A Keychain label too long for its row beside Change..., such as an email address.
const LONG_KEY_LABEL: &str = "platform-build-runner@engineering.example.io";

/// Lays the Settings window out at its default, intermediate and minimum widths and
/// has `check` look at it at each width.
fn at_settings_widths(app: &mut App, check: impl Fn(&Layout<'_>, f32)) {
    for width in [1040.0, 860.0, 760.0] {
        resize_settings(app, width);
        let layout = Layout::of(app.screen());
        assert_eq!(layout.edges("id:prefs-surface").width(), width);
        check(&layout, width);
    }
}

/// A machine with a 49-character name, a long jump host and a long Keychain label keeps them
/// inside the detail column of Settings › Machines at the window's default and minimum widths: the
/// name is cut with an ellipsis before the status and Test Connection, which stay whole, the jump
/// host is cut in its middle, and the key and the core update policy wrap, each value clear of its
/// button. Sign Out and Remove Machine ask with the full name. A short
/// user keeps to one line, uncut (BRUK-246).
#[test]
fn long_machine_values_and_confirmations_stay_inside_settings_machines() {
    use nsh_core::EllipsizeMode;

    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-machines").unwrap();
    app.press("id:prefs-tab-machines").unwrap();
    app.wait_for("Ubuntu 24.04.1 LTS").unwrap();

    // A machine with a long name, then a long jump host and SSH key.
    app.press("id:prefs-machine-add").unwrap();
    app.wait_for("id:prefs-new-machine-name").unwrap();
    app.type_text("id:prefs-new-machine-name", LONG_PREFS_MACHINE_NAME)
        .unwrap();
    app.type_text("id:prefs-new-machine-ipv4", "10.0.4.88")
        .unwrap();
    app.press("id:prefs-new-machine-submit").unwrap();
    app.wait_for(&format!("Added machine '{LONG_PREFS_MACHINE_NAME}'."))
        .unwrap();
    app.press("id:prefs-machine-edit-jump-host").unwrap();
    app.wait_for("id:prefs-inline-input").unwrap();
    app.type_text("id:prefs-inline-input", LONG_JUMP_HOST)
        .unwrap();
    app.press("role:button[Save Jump Host]").unwrap();
    app.wait_for(&format!("Jump host set to '{LONG_JUMP_HOST}'."))
        .unwrap();
    app.press("id:prefs-machine-change-ssh-key").unwrap();
    app.wait_for("id:prefs-inline-input").unwrap();
    app.clear("id:prefs-inline-input").unwrap();
    app.type_text("id:prefs-inline-input", LONG_KEY_LABEL)
        .unwrap();
    app.press("role:button[Save Key]").unwrap();
    app.wait_for(&format!("SSH key set to '{LONG_KEY_LABEL}'."))
        .unwrap();

    let detail = "id:prefs-machine-detail";
    at_settings_widths(&mut app, |layout, width| {
        layout.assert_within_sides(detail, "id:prefs-surface");

        // The name is cut before the status and Test Connection, which stay whole.
        let (header, name, actions) = (
            "id:prefs-machine-header",
            "id:prefs-machine-name",
            "id:prefs-machine-header-actions",
        );
        layout.assert_within_sides(header, detail);
        layout.assert_truncated(name, EllipsizeMode::Tail);
        layout.assert_inside(actions, header);
        layout.assert_one_line(&format!("{actions} >> text:Connected"));
        layout.assert_one_line("id:prefs-machine-test-connection >> text:Test Connection");
        assert!(layout.edges(name).right <= layout.edges(actions).left);

        // Each value stays clear of its button, which stays whole inside the column.
        for (value, button) in [
            ("id:prefs-machine-user", "id:prefs-machine-change-user"),
            (
                "id:prefs-machine-jump-host",
                "id:prefs-machine-edit-jump-host",
            ),
            (
                "id:prefs-machine-ssh-key",
                "id:prefs-machine-change-ssh-key",
            ),
            (
                "id:prefs-machine-data-schema",
                "id:prefs-machine-check-core",
            ),
            (
                "id:prefs-machine-core-updates",
                "id:prefs-machine-change-core-updates",
            ),
        ] {
            layout.assert_within_sides(button, detail);
            assert!(
                layout.edges(value).right <= layout.edges(button).left,
                "{value} runs under {button} at {width} points"
            );
        }
        layout.assert_one_line("id:prefs-machine-user");
        layout.assert_truncated("id:prefs-machine-jump-host", EllipsizeMode::Middle);
        layout.assert_wraps("id:prefs-machine-ssh-key");
        layout.assert_wraps("id:prefs-machine-core-updates");
    });

    // Native alerts keep the entire target name, even when Settings
    // truncates it. Cancel must leave the agent signed in.
    let alert = app.open_alert("id:prefs-machine-claude-auth");
    assert!(alert.title.unwrap().contains(LONG_PREFS_MACHINE_NAME));
    assert!(alert.message.unwrap().contains("isolated configuration"));
    app.choose_alert("Cancel");
    assert!(app.shows("/usr/local/bin/claude · isolated config · signed in inside Bruk"));

    let alert = app.open_alert("id:prefs-machine-remove");
    assert!(alert.title.unwrap().contains(LONG_PREFS_MACHINE_NAME));
    assert_eq!(
        alert.message.as_deref(),
        Some("Sessions on the host will keep running.")
    );
    app.choose_alert("Remove Machine");
    app.wait_for(&format!("Removed machine '{LONG_PREFS_MACHINE_NAME}'."))
        .unwrap();
}

#[test]
fn machine_tabs_follow_selection_and_reveal_status_without_running_commands() {
    use nsh_core::prelude::{Size, px};
    factory_flags::testing::enable(Flag::Machines);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.set_viewport(Size::new(px(960.0), px(640.0))).unwrap();
    app.press_key("alt+mod+m").unwrap();
    let tabs = "role:tablist[Machines] >> role:tab";
    let selected = "role:tab[build-box-01]";
    let windows = "role:tab[win-ci-02]";
    let last = "role:tab[mini-lab]";
    let first = "role:tab[This Mac]";
    let pane = "id:machines-list-pane";
    assert_eq!(app.screen().count(tabs).unwrap(), 5);
    assert!(app.screen().selected(selected).unwrap());
    app.tab_to(selected);
    app.assert_focus_after("down", windows);
    assert!(app.screen().selected(windows).unwrap());
    assert!(
        app.screen()
            .matches("id:machine-detail-header >> text:win-ci-02")
            .unwrap()
    );
    app.assert_focus_after("end", last);
    Layout::of(app.screen()).assert_inside(last, pane);
    assert!(app.screen().shows("No active sessions on mini-lab."));
    app.press_key("space").unwrap();
    assert!(app.screen().selected(last).unwrap());
    app.assert_focus_after("home", first);
    Layout::of(app.screen()).assert_inside(first, pane);
    app.assert_focus_after("down", selected);
    app.assert_focus_after("tab", "id:machine-action-terminal");
    app.assert_focus_after("shift+tab", selected);
    app.assert_focus_after("down", windows);
    assert!(app.screen().shows("Reconnect"));
    assert!(app.screen().shows(DEMO_FLEET_SUBTITLE));
    assert_eq!(app.screen().count(tabs).unwrap(), 5);
}
