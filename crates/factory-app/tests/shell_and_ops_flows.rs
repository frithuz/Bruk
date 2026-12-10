//! Headless Native Shell UI tests for the Dashboard, Inbox, Menus, and empty states.
//!
//! These run with the build's own flags; flows behind the `machines` flag live in
//! `machines_flows.rs`.

mod common;

use factory_flags::Flag;
use tempfile::TempDir;

#[allow(unused_imports)]
use common::*;

#[test]
fn dashboard_landing_page_renders_reference_metrics_and_interactive_controls() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    let mut app = start_with_demo_db(db_path);

    // Header and top-level KPI cards.
    assert!(app.screen().shows("Dashboard"));
    assert!(
        app.screen()
            .shows("All projects · Mon Nov 9 – Sun Nov 15, 2026")
    );
    assert!(app.screen().shows("14"));
    assert!(app.screen().shows("4 more than the week before"));
    assert!(app.screen().shows("11"));
    assert!(app.screen().shows("52"));
    assert!(app.screen().shows("46 succeeded · 6 failed"));
    assert!(app.screen().shows("18.4M"));
    assert!(app.screen().shows("$63.20"));
    assert!(app.screen().shows("31.5 h"));

    // Main sections and sample rows.
    assert!(app.screen().shows("Tokens per day"));
    assert!(app.screen().shows("Tokens by project"));
    assert!(app.screen().shows("Projects worked on"));
    assert!(app.screen().shows("Highest token runs & chats"));
    assert!(app.screen().shows("Dependency upgrade · run #6"));
    assert!(app.screen().shows("Time agents waited on you"));
    assert!(app.screen().shows("2 h 10 m"));
    assert!(app.screen().shows("Worth a look"));
    assert!(
        app.screen()
            .shows("Docs refresh failed 2 of its last 3 runs")
    );

    // Toggle Tokens per day between chart and table views.
    app.press("role:button[Show table]").unwrap();
    app.wait_for("Show chart").unwrap();
    assert!(app.screen().shows("Total"));
    app.press("role:button[Show chart]").unwrap();
    app.wait_for("Show table").unwrap();

    // Step backward a week and switch granularity to Month.
    app.press("role:button[Previous period]").unwrap();
    app.wait_for("2 weeks ago").unwrap();
    assert!(
        app.screen()
            .shows("All projects · Mon Nov 2 – Sun Nov 8, 2026")
    );

    app.press("role:button[Month]").unwrap();
    app.wait_for("November 2026").unwrap();
    assert!(
        app.screen()
            .shows("All projects · Sun Nov 1 – Mon Nov 30, 2026")
    );

    // Filter dashboard by clicking a project row in "Projects worked on".
    app.press("role:button[Week]").unwrap();
    app.wait_for("Last week").unwrap();
    app.press("role:button[Filter by api-gateway]").unwrap();
    app.wait_for("api-gateway · Mon Nov 9 – Sun Nov 15, 2026")
        .unwrap();
}

/// Outside Demo Mode the period buttons step back through the weeks Bruk recorded runs in, as
/// far as the oldest.
#[test]
fn dashboard_period_buttons_step_back_to_a_recorded_run_outside_demo_mode() {
    const RUN: &str = "Release notes #3";
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    {
        let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
        let project = db
            .register_project("billing-api", "/workspace/billing-api", "main", "")
            .unwrap();
        let started_at = in_last_week();
        db.save_workflow_run(&factory_core::PersistedWorkflowRun {
            id: "run-3".to_owned(),
            project_id: project.id,
            project_name: "billing-api".to_owned(),
            workflow_id: "release-notes".to_owned(),
            workflow_name: "Release notes".to_owned(),
            run_number: 3,
            status: factory_core::RunExecutionState::Succeeded,
            provider: "Claude".to_owned(),
            issue_number: None,
            branch_name: "agent/release-notes".to_owned(),
            total_tokens: 1_200_000,
            total_cost_micros: 4_000_000,
            duration_ms: 600_000,
            summary: "Wrote the release notes".to_owned(),
            view: factory_core::WorkflowRunViewData::empty("billing-api", "Release notes"),
            started_at,
            finished_at: Some(started_at + 600),
        })
        .unwrap();
    }

    let mut app = start_with_db(db_path);
    app.wait_for("This week").unwrap();
    assert!(!app.screen().shows(RUN));

    app.press("role:button[Previous period]").unwrap();
    app.wait_for("Last week").unwrap();
    assert!(app.screen().shows(RUN));
    assert!(app.screen().shows("1 succeeded · 0 failed"));
    // Nothing was recorded before it.
    assert!(
        !app.screen()
            .enabled("role:button[Previous period]")
            .unwrap()
    );
}

/// Noon on the Thursday of last week by this Mac's calendar, which the Dashboard's weeks follow
/// (they start on Mondays), in Unix seconds: in last week whatever day today is.
fn in_last_week() -> i64 {
    use chrono::{Datelike, Local, NaiveTime, TimeDelta};

    let today = Local::now().date_naive();
    let this_monday = today - TimeDelta::days(today.weekday().num_days_from_monday().into());
    (this_monday - TimeDelta::days(4))
        .and_time(NaiveTime::from_hms_opt(12, 0, 0).unwrap())
        .and_local_timezone(Local)
        .earliest()
        .unwrap()
        .timestamp()
}

#[test]
fn inbox_view_updates_sidebar_badges() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    let mut app = start_with_demo_db(db_path);

    // Navigate to Inbox inside the primary window and answer a waiting request.
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for("5 agents waiting · oldest 25 min · 3 still working")
        .unwrap();
    assert!(app.window_state("inbox").unwrap().is_none());
    app.press("id:inbox-allow-once").unwrap();
    app.wait_for("4 agents waiting · oldest 25 min · 3 still working")
        .unwrap();
}

#[test]
fn registers_project_in_sqlite_and_reloads_on_restart() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("software-factory").join("factory.db");

    {
        let mut app = start_with_db(db_path.clone());
        app.press("role:button[Register Project]").unwrap();
        app.wait_for("Add a project").unwrap();
        app.press("id:register-mode-link").unwrap();
        assert!(!app.screen().enabled("role:button[Link Project]").unwrap());

        app.type_text("text:Project name", "billing-api").unwrap();
        app.type_text("text:Repository path", "/workspace/billing-api")
            .unwrap();
        app.press("role:button[Link Project]").unwrap();
        app.wait_for("Registered project 'billing-api'").unwrap();
        assert!(app.screen().shows("/workspace/billing-api"));

        // Duplicate repository path should be rejected by SQLite UNIQUE constraint.
        app.type_text("text:Project name", "billing-dup").unwrap();
        app.type_text("text:Repository path", "/workspace/billing-api")
            .unwrap();
        app.press("role:button[Link Project]").unwrap();
        app.wait_for(
            "a project is already registered for repository path '/workspace/billing-api'",
        )
        .unwrap();
    }

    // Reopen the app against the same SQLite DB and verify persistence in the sidebar.
    let mut reopened = start_with_db(db_path);
    reopened.wait_for("billing-api").unwrap();
    reopened.press("billing-api >> nth=0").unwrap();
    // A project opens on its Workspace page.
    reopened.wait_for("/workspace/billing-api").unwrap();
    assert!(reopened.screen().shows("Fix issue"));
}

#[test]
fn rejects_a_second_project_with_a_name_already_in_use() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let mut app = start_with_db(db_path.clone());
    app.press("role:button[Register Project]").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", "billing-api").unwrap();
    app.type_text("text:Repository path", "/workspace/billing-api")
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'billing-api'").unwrap();

    // Settings, work queues and workflows are kept per project name, so another project can't
    // take a name that's in use, whatever its case.
    app.type_text("text:Project name", "Billing-API").unwrap();
    app.type_text("text:Repository path", "/workspace/billing-api-2")
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("a project named 'Billing-API' is already registered; pick another name")
        .unwrap();
    let projects = factory_core::ProjectDatabase::open(&db_path)
        .unwrap()
        .list_projects()
        .unwrap();
    assert_eq!(projects.len(), 1);
}

#[test]
fn preferences_window_manages_providers_tabs_and_persists_to_sqlite() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    {
        let mut app = start_with_demo_db(db_path.clone());
        assert!(app.window_state("preferences").unwrap().is_none());

        // Sidebar does not expose a Settings button; open via the app menu shortcut (⌘,).
        assert!(!app.screen().matches("role:button[Settings]").unwrap());
        app.press_key("mod+,").unwrap();
        app.wait_for("jonathan@garbee.me · Max").unwrap();
        assert!(app.window_state("preferences").unwrap().is_some());

        // Providers lists the agents only, each with what its last check found, Claude selected.
        assert!(app.screen().shows("jonathan@garbee.me · Pro"));
        assert!(!app.screen().shows("OpenRouter"));
        assert!(!app.screen().shows("Acme team"));

        // The Add Account menu offers the agents only; Demo Mode has all of them added.
        app.press("role:button[Add Account]").unwrap();
        app.wait_for("Show Claude").unwrap();
        assert!(app.screen().shows("Show Codex"));
        assert!(app.screen().shows("Show Antigravity"));
        assert!(!app.screen().shows("Add OpenRouter key..."));
        app.press("role:button[Add Account]").unwrap();
        assert!(!app.screen().shows("Show Claude"));

        // Switch across other Preferences tabs and verify their controls.
        app.press("id:prefs-tab-appearance").unwrap();
        app.wait_for("Log & code font size").unwrap();
        app.press("role:button[Dark]").unwrap();

        app.press("id:prefs-tab-general").unwrap();
        app.wait_for("Default landing view").unwrap();

        // Modules lists what the module host loaded, not Demo Mode samples. (Tests here run side
        // by side and share the process's module host, so which state it is in varies.)
        app.press("id:prefs-tab-modules").unwrap();
        app.wait_for("Modules add to what Bruk can do. Each asks for the access it needs, and Bruk refuses it anything else.").unwrap();
        assert!(!app.screen().shows("GitHub Issues & Pull Requests"));

        app.press("id:prefs-tab-advanced").unwrap();
        app.wait_for("Run workspaces").unwrap();

        // Close the secondary Preferences window cleanly.
        app.press_window_close("preferences").unwrap();
        assert!(app.window_state("preferences").unwrap().is_none());
    }

    // Reopen app against a real (non-demo) SQLite database and verify real preferences persist
    // cleanly without any Demo Mode fixtures leaking in.
    let real_temp = TempDir::new().unwrap();
    let real_db_path = real_temp.path().join("factory.db");
    {
        let mut real_app = start_with_db(real_db_path.clone());
        real_app.press_key("mod+,").unwrap();
        real_app.wait_for("No agents yet").unwrap();
        assert!(!real_app.screen().shows("Acme team"));
        assert!(!real_app.screen().shows("OpenRouter"));

        real_app.press("id:prefs-tab-appearance").unwrap();
        real_app.wait_for("Log & code font size").unwrap();
        real_app.press("role:button[Dark]").unwrap();
        real_app.press_window_close("preferences").unwrap();
    }

    let saved = factory_core::ProjectDatabase::open(&real_db_path)
        .unwrap()
        .load_preferences()
        .unwrap()
        .unwrap();
    assert!(!saved.demo_mode);
    assert_eq!(saved.appearance.mode, factory_core::AppearanceMode::Dark);

    let mut reopened = start_with_db(real_db_path);
    reopened.press_key("mod+,").unwrap();
    reopened.wait_for("No agents yet").unwrap();
    assert!(!reopened.screen().shows("Acme team"));
}

#[test]
fn preferences_opens_centred_on_the_main_window_and_escape_closes_it() {
    // Preferences is a window of its own rather than a dialog attached to the main window
    // (BRUK-205), and still opens over the middle of it and closes on Escape.
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));
    app.press_key("mod+,").unwrap();
    app.wait_for("No agents yet").unwrap();

    let main = app.window_state("main").unwrap().unwrap().bounds;
    let prefs = app.window_state("preferences").unwrap().unwrap().bounds;
    let centre = |b: nsh_core::geometry::Bounds<nsh_core::geometry::Points>| {
        (
            b.origin.x.0 + b.size.width.0 / 2.0,
            b.origin.y.0 + b.size.height.0 / 2.0,
        )
    };
    let (main_x, main_y) = centre(main);
    let (prefs_x, prefs_y) = centre(prefs);
    assert!(
        (main_x - prefs_x).abs() < 1.0 && (main_y - prefs_y).abs() < 1.0,
        "Preferences at {prefs:?} isn't centred on the main window at {main:?}"
    );

    app.press_key("escape").unwrap();
    assert!(app.window_state("preferences").unwrap().is_none());
}

/// A Licenses row's test id for a license's SPDX id or a crate's name: `apache-2-0`.
fn row_id(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

#[test]
fn licenses_window_shows_what_bruk_ships_and_its_licenses() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));
    assert!(app.window_state("licenses").unwrap().is_none());

    // Bruk › Licenses…, which the command palette offers too, as it does the menus' commands.
    app.press_key("mod+k").unwrap();
    app.wait_for("id:command-palette-input").unwrap();
    app.type_text("id:command-palette-input", "acknowledgements")
        .unwrap();
    app.wait_for("Licenses…").unwrap();
    app.press("id:palette-licenses").unwrap();
    app.wait_for("Atkinson Hyperlegible Next and Atkinson Hyperlegible Mono")
        .unwrap();
    assert!(app.window_state("licenses").unwrap().is_some());

    // The fonts come first, with their license whole: their copyright and Reserved Font Names.
    assert_shows_license(&app, factory_licenses::FONTS.text);

    // The rest follows what this build lists, whichever crates and versions those are.
    match factory_licenses::missing_crates() {
        None => {
            // Each license the crates are used under, the one most use first; each shows its
            // texts under the crates that use them.
            let groups = factory_licenses::crate_licenses();
            assert!(app.screen().shows(&format!(
                "Rust crates · {}",
                factory_licenses::crate_count()
            )));
            for group in [&groups[0], &groups[groups.len() - 1]] {
                assert!(app.screen().shows(&match group.crates {
                    1 => "1 crate".to_owned(),
                    n => format!("{n} crates"),
                }));
                app.press(&format!("id:licenses-row-{}", row_id(group.id)))
                    .unwrap();
                let first = &group.texts[0];
                let used_by: Vec<String> = first.used_by.iter().map(ToString::to_string).collect();
                app.wait_for(&format!("text:{}", used_by.join(", ")))
                    .unwrap();
                assert_shows_license(&app, first.text);
                assert!(
                    !app.screen()
                        .shows(&license_paragraphs(factory_licenses::FONTS.text)[0])
                );
            }

            // A text that's the license's standard one says so, as these crates have no copy.
            if let Some(group) = groups.iter().find(|group| group.texts[0].standard) {
                app.press(&format!("id:licenses-row-{}", row_id(group.id)))
                    .unwrap();
                app.wait_for(factory_licenses::STANDARD_TEXT_NOTE).unwrap();
            }
        }
        Some(_) => {
            // A development build made without cargo-about says so in their place.
            assert!(app.screen().matches("id:licenses-missing").unwrap());
            assert!(app.screen().shows("Not in this build"));
        }
    }

    // The Rust standard library, which every Rust program builds in, with its notices.
    app.press("id:licenses-row-std").unwrap();
    match factory_licenses::std_library() {
        Ok(std) => {
            app.wait_for(&format!("Built into Bruk by {}", std.toolchain))
                .unwrap();
            assert!(app.screen().shows(std.about));
            app.wait_for(&format!("text:{}", std.notices[0].covers.join(", ")))
                .unwrap();
            assert_shows_license(&app, std.notices[0].text);
        }
        Err(_) => app.wait_for("id:licenses-std-missing").unwrap(),
    }

    // And what the crates embed, while they're in the app: two-face's syntax definitions and
    // themes.
    for works in factory_licenses::embedded() {
        app.press(&format!(
            "id:licenses-row-embedded-{}",
            row_id(works.by.name)
        ))
        .unwrap();
        app.wait_for(&format!("Embedded in {}", works.by)).unwrap();
        assert!(app.screen().shows(works.about));
        assert_shows_license(&app, works.notices[0].text);
    }

    app.press("id:licenses-row-fonts").unwrap();
    app.wait_for("Atkinson Hyperlegible Next and Atkinson Hyperlegible Mono")
        .unwrap();

    // File › Close Window (⌘W) closes it while it's in front, as Escape does.
    app.press_key("mod+w").unwrap();
    assert!(app.window_state("licenses").unwrap().is_none());
    app.press_key("mod+k").unwrap();
    app.wait_for("id:command-palette-input").unwrap();
    app.type_text("id:command-palette-input", "licenses")
        .unwrap();
    app.wait_for("id:palette-licenses").unwrap();
    app.press("id:palette-licenses").unwrap();
    app.wait_for("Atkinson Hyperlegible Next and Atkinson Hyperlegible Mono")
        .unwrap();
    app.press_key("escape").unwrap();
    assert!(app.window_state("licenses").unwrap().is_none());
}

/// A license's paragraphs, the runs of lines between blank ones, as the Licenses window shows them:
/// a text for each.
fn license_paragraphs(license: &str) -> Vec<String> {
    license
        .split("\n\n")
        .map(str::trim)
        .filter(|paragraph| !paragraph.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Asserts that the Licenses window shows all of `license`, each of its paragraphs.
fn assert_shows_license(app: &nsh_testing::Headless, license: &str) {
    let texts = app.screen().texts();
    for paragraph in license_paragraphs(license) {
        assert!(
            texts.iter().any(|text| text.trim() == paragraph),
            "{paragraph:?} isn't shown"
        );
    }
}

/// The font license has two rows of 59 dashes, which have nowhere to break. At the Licenses
/// window's minimum width, 680 points, they show whole (BRUK-238): the paragraph that holds them is
/// as wide as they are, past the card's edge, and the license's text scrolls sideways to them. The
/// paragraphs around it still wrap at the card's width, and they all select together. At the
/// window's usual width the rows of dashes fit in the card, as they did.
#[test]
fn licenses_window_shows_the_font_licenses_rows_of_dashes_whole_at_its_minimum_width() {
    use nsh_core::prelude::{Size, px};

    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));
    app.press_key("mod+k").unwrap();
    app.wait_for("id:command-palette-input").unwrap();
    app.type_text("id:command-palette-input", "licenses")
        .unwrap();
    app.wait_for("id:palette-licenses").unwrap();
    app.press("id:palette-licenses").unwrap();
    app.wait_for("Atkinson Hyperlegible Next and Atkinson Hyperlegible Mono")
        .unwrap();

    let paragraphs = license_paragraphs(factory_licenses::FONTS.text);
    let find = |start: &str| {
        let paragraph = paragraphs
            .iter()
            .find(|paragraph| paragraph.starts_with(start))
            .unwrap_or_else(|| panic!("the font license has no paragraph starting {start:?}"));
        (
            format!("id:licenses-text >> text:{paragraph}"),
            paragraph.lines().count(),
        )
    };
    let (dashes, _) = find(&"-".repeat(59));
    let (preamble, preamble_lines) = find("PREAMBLE\n");

    {
        let layout = Layout::of(app.screen());
        layout.assert_inside(&dashes, "id:licenses-text");
        layout.assert_inside(&preamble, "id:licenses-text");
    }

    resize_window_holding(
        &mut app,
        "id:licenses-detail",
        Size::new(px(680.0), px(480.0)),
    );
    let layout = Layout::of(app.screen());
    // The list keeps its 264 points, and the selected license has the rest.
    assert_eq!(layout.edges("id:licenses-detail").width(), 680.0 - 264.0);
    // The text runs on below the window, for its list to scroll to, but not past its sides.
    let (block, detail) = (
        layout.edges("id:licenses-text"),
        layout.edges("id:licenses-detail"),
    );
    assert!(
        block.left >= detail.left && block.right <= detail.right,
        "{block:?} runs past the sides of {detail:?}"
    );

    layout.assert_lines_whole(&dashes);
    assert!(
        layout.edges(&dashes).right > layout.edges("id:licenses-text").right,
        "{:?} fits in {:?}: the window isn't narrow enough to need scrolling",
        layout.edges(&dashes),
        layout.edges("id:licenses-text")
    );
    layout.assert_scrolls_sideways_to("id:licenses-text", &dashes);

    layout.assert_inside(&preamble, "id:licenses-text");
    let lines = layout.lines(&preamble);
    assert!(
        lines > preamble_lines,
        "{preamble} is on {lines} lines: its {preamble_lines} don't wrap"
    );

    assert!(app.screen().in_selectable_view(&dashes).unwrap());
    assert!(app.screen().in_selectable_view(&preamble).unwrap());
}

#[test]
fn application_menu_shortcuts_navigate_views_and_toggle_sidebar() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    let mut app = start_with_demo_db(db_path);

    // Window menu shortcuts switch top-level views inside the primary window.
    app.press_key("mod+i").unwrap();
    app.wait_for("5 agents waiting · oldest 25 min · 3 still working")
        .unwrap();
    assert!(app.window_state("inbox").unwrap().is_none());

    app.press_key("mod+shift+d").unwrap();
    app.wait_for("Issues resolved").unwrap();

    // View › Hide Sidebar / Show Sidebar (⌃⌘S).
    assert!(app.screen().shows("Projects"));
    app.press_key("ctrl+cmd+s").unwrap();
    assert!(!app.screen().shows("Projects"));
    app.press_key("ctrl+cmd+s").unwrap();
    app.wait_for("Projects").unwrap();

    // App › Settings… (⌘,) and File › Close Window (⌘W) closes Preferences when focused.
    app.press_key("mod+,").unwrap();
    app.wait_for("jonathan@garbee.me · Max").unwrap();
    assert!(app.window_state("preferences").unwrap().is_some());

    app.press_key("mod+w").unwrap();
    assert!(app.window_state("preferences").unwrap().is_none());

    // File › New Project… (⇧⌘N) opens project registration.
    app.press_key("mod+shift+n").unwrap();
    app.wait_for("Add a project").unwrap();
}

#[test]
fn machines_stay_unreachable_without_the_machines_build_flag() {
    // Flags are fixed per build, so there is nothing to hide when the feature is compiled in.
    if Flag::Machines.compiled_in() {
        return;
    }
    let temp = TempDir::new().unwrap();

    {
        let mut app = start_with_demo_db(temp.path().join("demo.db"));

        // No sidebar entry, and the Window › Machines shortcut does nothing.
        assert!(app.screen().shows("Inbox"));
        assert!(!app.screen().matches("id:sidebar-machines-btn").unwrap());
        assert!(!app.screen().shows("Machines"));
        let _ = app.press_key("alt+mod+m");
        assert!(app.screen().shows("Issues resolved"));
        assert!(!app.screen().shows("Add Machine..."));

        // Project Settings offers no runner to prefer.
        app.press_key("mod+shift+,").unwrap();
        app.wait_for("api-gateway · Issues & intake").unwrap();
        app.press("id:ps-tab-agents-limits").unwrap();
        app.wait_for("Sandbox mode").unwrap();
        assert!(!app.screen().shows("Sandbox & runners"));
        assert!(!app.screen().shows("Preferred runner"));
        assert!(!app.screen().shows("Mac Studio"));

        // Preferences has no Machines tab and does not offer Machines as a landing view.
        app.press_key("mod+,").unwrap();
        app.wait_for("id:prefs-tab-modules").unwrap();
        assert!(!app.screen().matches("id:prefs-tab-machines").unwrap());
        app.press("id:prefs-tab-general").unwrap();
        app.wait_for("Default landing view").unwrap();
        assert!(app.screen().shows("Inbox"));
        assert!(!app.screen().shows("Machines"));
    }

    // The empty Dashboard keeps its other shortcuts but drops the Machines one.
    let app = start_with_db(temp.path().join("fresh.db"));
    assert!(app.screen().shows("Configure Providers…"));
    assert!(!app.screen().matches("id:dashboard-empty-machines").unwrap());
}

#[test]
fn run_pause_controls_stay_hidden_without_the_run_pause_build_flag() {
    // Flags are fixed per build, so there is nothing to hide when the feature is compiled in.
    if Flag::RunPause.compiled_in() {
        return;
    }
    let temp = TempDir::new().unwrap();

    {
        let mut app = start_with_demo_db(temp.path().join("demo.db"));

        // The Inbox has no Pause All Agents button.
        app.press_key("mod+i").unwrap();
        app.wait_for("Blocking a run · oldest first").unwrap();
        assert!(!app.screen().matches("id:inbox-pause-all").unwrap());
        assert!(!app.screen().shows("Pause All Agents"));

        // The run view keeps Stop but has no Pause button, Run › Pause (⌘.) is gone, and the
        // command palette offers no pause.
        app.press("id:sidebar-workflow-1-release-prep").unwrap();
        app.wait_for("api-gateway · Run #42").unwrap();
        assert!(app.screen().matches("id:wf-header-stop").unwrap());
        assert!(!app.screen().matches("id:wf-header-pause").unwrap());
        let _ = app.press_key("mod+.");
        assert!(app.screen().shows("Running · step 3 of 5"));
        app.press("id:wf-header-search").unwrap();
        app.wait_for("Switch to Diff tab").unwrap();
        assert!(!app.screen().shows("Pause or Resume Run"));
    }

    // The menu bar popover has no Pause All Agents row either.
    let popover_db = temp.path().join("popover.db");
    enable_demo_mode_in_db(&popover_db);
    let mut app = start_menubar_popover(popover_db);
    app.wait_for("Waiting on you · 5").unwrap();
    assert!(app.screen().shows("Snooze Notifications for 1 Hour"));
    assert!(!app.screen().matches("id:menubar-pause-agents").unwrap());
    assert!(!app.screen().shows("Pause All Agents"));
}

/// Writes `.agents/bruk/workflows/tag.yaml` into `root`: Tag, one shell step that asks for nothing.
fn project_with_a_tag_workflow(root: &std::path::Path) {
    let workflows = root.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    std::fs::write(
        workflows.join("tag.yaml"),
        "id: tag\nname: Tag\ndescription: Tags a release\nsteps:\n  - kind: shell_command\n    id: tag\n    name: Tag\n    command: echo tagged\n",
    )
    .unwrap();
}

/// Leaves project 1's Run history for its Work queue.
fn leave_the_run_history(app: &mut nsh_testing::Headless) {
    app.press("id:sidebar-work-queue-1").unwrap();
    app.wait_for_gone("id:runs-page", std::time::Duration::from_secs(10))
        .unwrap();
}

/// A project opens on its Workspace page from Register Project's Open Workspace and a click on it
/// in the sidebar, and on its Run history from the Workspace page's runs card, its Run history
/// row, Run › Run History (⌘Y) and the command palette's Go to Run History (BRUK-218). Settings ›
/// General offers the Workspace as the landing view, and Bruk then opens on it, listing the
/// project's runs.
#[test]
fn projects_open_on_their_workspace_and_run_history_from_every_entry_point() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let payments = temp.path().join("payments");
    project_with_a_tag_workflow(&payments);

    {
        let mut app = start_with_db(db_path.clone());
        app.press("role:button[Register Project]").unwrap();
        app.wait_for("Add a project").unwrap();
        app.press("id:register-mode-link").unwrap();
        app.type_text("text:Project name", "payments").unwrap();
        app.type_text("text:Repository path", &payments.display().to_string())
            .unwrap();
        app.press("role:button[Link Project]").unwrap();
        app.wait_for("Registered project 'payments'").unwrap();
        assert!(!app.screen().shows("Open Work Queue"));
        app.press("role:button[Open Workspace]").unwrap();
        app.wait_for("id:workspace-runs-summary").unwrap();

        // Tag runs from the page, and its run view replaces it; a click on the project in the
        // sidebar opens the page again, listing the run.
        app.press("id:workspace-workflow-tag").unwrap();
        app.press("id:workspace-run").unwrap();
        app.wait_for("id:workspace-run-card").unwrap();
        app.press("id:workspace-run-start").unwrap();
        app.wait_for("Completed 'Tag' (1 step)").unwrap();
        assert!(!app.screen().matches("id:workspace-runs-summary").unwrap());
        app.press("id:sidebar-project-1").unwrap();
        app.wait_for("id:workspace-run-row-1 >> text:Done").unwrap();

        // The page's runs card opens the project's Run history, listing the run, and so do its
        // Run history row, Run › Run History and Go to Run History.
        app.press("id:workspace-open-runs-summary").unwrap();
        app.wait_for("id:runs-row-1 >> text:Done").unwrap();
        assert!(!app.screen().matches("id:workspace-runs-summary").unwrap());
        leave_the_run_history(&mut app);
        app.press("id:sidebar-run-history-1").unwrap();
        app.wait_for("id:runs-row-1").unwrap();
        leave_the_run_history(&mut app);
        app.press_key("mod+y").unwrap();
        app.wait_for("id:runs-row-1").unwrap();
        leave_the_run_history(&mut app);
        app.press_key("mod+k").unwrap();
        app.wait_for("id:command-palette-input").unwrap();
        app.type_text("id:command-palette-input", "run history")
            .unwrap();
        app.wait_for("Go to Run History").unwrap();
        app.press("Go to Run History").unwrap();
        app.wait_for("id:runs-row-1").unwrap();
        // The run opens from there.
        app.press("id:runs-row-1").unwrap();
        app.wait_for("id:wf-run-state-pill").unwrap();
        assert!(app.screen().shows("Run #1"));

        // Settings › General offers the Workspace as the landing view.
        app.press_key("mod+,").unwrap();
        app.wait_for("id:prefs-tab-general").unwrap();
        app.press("id:prefs-tab-general").unwrap();
        app.wait_for("Default landing view").unwrap();
        app.press("role:button[Workspace]").unwrap();
    }

    // Bruk then opens on the project's Workspace page, listing the run SQLite saved.
    let mut app = start_with_db(db_path);
    app.wait_for("id:workspace-runs-summary").unwrap();
    app.wait_for("id:workspace-run-row-1 >> text:Done").unwrap();
    assert!(app.screen().matches("id:workspace-workflow-tag").unwrap());
}

#[test]
fn menubar_popover_handles_quick_answers_and_opens_inbox_in_primary_window() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    enable_demo_mode_in_db(&db_path);

    let mut app = start_menubar_popover(db_path);
    app.wait_for("Waiting on you · 5").unwrap();

    // Popover is open as a floating popup window; Inbox lives in the primary window.
    assert!(app.window_state("menubar-popover").unwrap().is_some());
    assert!(app.window_state("inbox").unwrap().is_none());

    // Verify all 5 reference menu bar rows and footer actions from 10 AttentionSurfaces.png.
    assert!(app.screen().shows("3 agents working"));
    assert!(app.screen().shows("Run npm run lint -- --fix"));
    assert!(app.screen().shows("Install @vitest/coverage-v8"));
    assert!(app.screen().shows("Which pricing page to link?"));
    assert!(app.screen().shows("Review before pull request"));
    assert!(app.screen().shows("Loop ran out of attempts"));
    assert!(app.screen().shows("Open Inbox"));
    assert!(app.screen().shows("Snooze Notifications for 1 Hour"));

    // Quick-answer the low-risk lint command directly from the menu bar popover.
    app.press("id:menubar-allow-req-8f2c").unwrap();
    app.wait_for("Waiting on you · 4").unwrap();
    assert!(!app.screen().shows("Run npm run lint -- --fix"));

    // Snooze Notifications from the popover footer (Pause All Agents sits behind the `run-pause`
    // flag; see `flagged_controls_flows.rs`).
    app.press("id:menubar-snooze-notifications").unwrap();
    app.wait_for("Snoozed (60 min) — Resume").unwrap();

    // Clicking "Answer..." on the Claude question closes the popover and switches
    // the primary window to Inbox focused directly on that request.
    app.press("id:menubar-action-req-5a19").unwrap();
    app.wait_for("4 agents waiting · oldest 25 min · 3 still working")
        .unwrap();
    assert!(app.window_state("menubar-popover").unwrap().is_none());
    assert!(app.window_state("inbox").unwrap().is_none());
    assert!(
        app.screen()
            .shows("Which pricing page should the comparison table link to?")
    );
    assert!(app.screen().shows("Send Answer"));
}

#[test]
fn inbox_view_renders_reference_layout_and_interactive_flows() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    let mut app = start_with_demo_db(db_path);

    // Open Inbox inside the primary window via ⌘I.
    app.press_key("mod+i").unwrap();
    app.wait_for("Blocking a run · oldest first").unwrap();
    assert!(app.window_state("inbox").unwrap().is_none());

    // Verify 08 Inbox.png reference header, list items, and default selected permission detail.
    assert!(app.screen().shows("All 5"));
    assert!(app.screen().shows("Permissions"));
    assert!(app.screen().shows("Questions"));
    assert!(app.screen().shows("Reviews"));
    assert!(app.screen().shows("Loop ran out of attempts"));
    assert!(app.screen().shows("Review before the pull request"));
    assert!(app.screen().shows("Claude has a question"));
    assert!(app.screen().shows("Codex wants to run a command"));
    assert!(app.screen().shows("Answered today · 6"));

    assert!(
        app.screen()
            .shows("api-gateway › Dependency upgrade › run #44 · build-box-01")
    );
    assert!(app.screen().shows("Step 2 paused · attempt 1 of 3"));
    assert!(app.screen().shows("Other runs keep going"));
    assert!(app.screen().shows("Open run"));
    assert!(app.screen().shows(
        "Coverage reporting needs the v8 provider, and it isn't installed in this project yet."
    ));
    assert!(
        app.screen()
            .shows("npm install --save-dev @vitest/coverage-v8")
    );
    assert!(app.screen().shows("Network access"));
    assert!(
        app.screen()
            .shows("Changes package.json, package-lock.json")
    );
    assert!(app.screen().shows("Not in this step's allowed commands"));
    // A request from one agent shows that agent's badge.
    assert!(app.screen().matches("id:inbox-why-agent-badge").unwrap());
    assert!(app.screen().shows("Allow Once"));
    assert!(app.screen().shows("Allow for This Run"));
    assert!(app.screen().shows("Always Allow..."));
    assert!(app.screen().shows("Deny"));
    assert!(
        app.screen()
            .shows("Always Allow adds this rule to the Fix issue workflow")
    );
    assert!(app.screen().shows("npm install --save-dev @vitest/*"));
    assert!(app.screen().shows("Note to the agent"));
    assert!(
        app.screen()
            .shows("If unanswered by 8:05 PM, this is denied and Codex is told no one answered.")
    );
    assert!(app.screen().shows("Waiting rules"));
    assert!(app.screen().shows("Move between requests"));
    assert!(app.screen().shows("Primary answer"));

    // Toggle Waiting rules panel.
    app.press("id:inbox-waiting-rules-btn").unwrap();
    app.wait_for("• Menu bar badge turns orange and sends a silent reminder after 15 min.")
        .unwrap();
    app.press("id:inbox-waiting-rules-close").unwrap();

    // Edit command before allowing, then save an Always Allow rule for the workflow.
    app.press("id:inbox-edit-command-btn").unwrap();
    app.wait_for("id:inbox-command-input").unwrap();
    app.press("id:inbox-edit-command-btn").unwrap();

    app.press("id:inbox-always-allow-btn").unwrap();
    app.wait_for("id:inbox-save-rule-workflow").unwrap();
    app.press("id:inbox-save-rule-workflow").unwrap();
    app.wait_for("4 agents waiting · oldest 25 min · 3 still working")
        .unwrap();
    assert!(app.screen().shows("Answered today · 7"));

    // Filter to Questions and answer Claude's question.
    app.press("id:inbox-filter-questions").unwrap();
    app.wait_for("Which pricing page should the comparison table link to?")
        .unwrap();
    app.press("id:inbox-question-opt-enterprise").unwrap();
    app.press("id:inbox-send-answer").unwrap();
    app.wait_for("3 agents waiting · oldest 25 min · 3 still working")
        .unwrap();

    // Switch back to All, approve the Review gate, and inspect Answered today.
    app.press("id:inbox-filter-all").unwrap();
    app.press("id:inbox-row-req-71d0").unwrap();
    app.wait_for("Approve & Open PR").unwrap();
    assert!(app.screen().shows("src/auth/retry.ts"));
    app.press("id:inbox-approve-review").unwrap();
    app.wait_for("2 agents waiting · oldest 25 min · 3 still working")
        .unwrap();

    // Expand Answered today and inspect a completed item.
    app.press("id:inbox-answered-toggle").unwrap();
    app.wait_for("id:inbox-answered-row-req-71d0").unwrap();
    app.press("id:inbox-answered-row-req-71d0").unwrap();
    app.wait_for("Approved & opened PR").unwrap();

    // Open the underlying run in the primary window, then return to Inbox via ⌘I.
    app.press("id:inbox-open-run").unwrap();
    app.wait_for("Edit Workflow").unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for("Blocking a run · oldest first").unwrap();
}

#[test]
fn fresh_launch_without_demo_mode_shows_proper_empty_states_across_views() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    let mut app = start_with_db(db_path.clone());

    // Dashboard starts in a clean empty onboarding state with no fake sample data.
    assert!(app.screen().shows("Welcome to Bruk"));
    assert!(app.screen().shows("Register a Project"));
    assert!(app.screen().shows("Configure Providers…"));
    assert!(
        app.screen()
            .shows("Want to preview visuals with sample data? Enable Demo Mode in the Bruk menu.")
    );
    assert!(app.screen().shows("No projects yet"));
    assert!(!app.screen().shows("None connected"));
    assert!(!app.screen().shows("api-gateway"));
    assert!(!app.screen().shows("18.4M"));
    assert!(!app.screen().shows("$63.20"));

    // Inbox shows an empty caught-up state with no fake requests or answered history.
    app.press_key("mod+i").unwrap();
    app.wait_for("No waiting requests · Idle").unwrap();
    assert!(app.screen().shows("All caught up"));
    assert!(app.screen().shows("No waiting requests"));
    assert!(!app.screen().shows("Answered today · 6"));
    assert!(!app.screen().shows("@vitest/coverage-v8"));

    // Preferences lists no agents, Claude included, and no fake modules.
    app.press_key("mod+,").unwrap();
    app.wait_for("No agents yet").unwrap();
    assert!(
        app.screen()
            .shows("Add an agent to run workflow steps and chats.")
    );
    assert!(!app.screen().shows("OpenRouter"));
    for agent in ["Claude", "Codex", "Antigravity"] {
        assert!(
            !app.screen()
                .matches(&format!("role:button[{agent}]"))
                .unwrap(),
            "{agent} is listed"
        );
    }
    assert!(!app.screen().shows("jonathan@garbee.me"));
    assert!(!app.screen().shows("Acme team"));

    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for("Modules add to what Bruk can do. Each asks for the access it needs, and Bruk refuses it anything else.").unwrap();
    assert!(!app.screen().shows("GitHub Issues & Pull Requests"));

    app.press_window_close("preferences").unwrap();

    // Menu bar popover also shows a clean empty state when Demo Mode is disabled.
    let mut popover_app = start_menubar_popover(db_path);
    popover_app
        .wait_for("No agents are waiting on you")
        .unwrap();
    assert!(popover_app.screen().shows("All caught up"));
    assert!(popover_app.screen().shows("No active agents"));
}

#[test]
fn registered_project_without_demo_mode_shows_clean_empty_project_views() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    let mut app = start_with_db(db_path);

    // Register a real local project without Demo Mode enabled.
    app.press("id:dashboard-empty-register-project").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", "my-service").unwrap();
    app.type_text("text:Repository path", "/workspace/my-service")
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'my-service'").unwrap();

    // Dashboard now shows empty card states for the tracked project without fake telemetry.
    app.press_key("mod+shift+d").unwrap();
    app.wait_for("No token usage in this period").unwrap();
    assert!(app.screen().shows("my-service"));
    assert!(app.screen().shows("No provider usage recorded yet."));
    assert!(!app.screen().shows("api-gateway"));

    // Work queue for the real project shows a proper empty state with no fake issues.
    app.press("id:sidebar-work-queue-1").unwrap();
    app.wait_for("my-service · No issue source connected")
        .unwrap();
    assert!(app.screen().shows("Work queue is empty"));
    assert!(app.screen().shows("Configure Issue Source…"));
    assert!(!app.screen().shows("acme/my-service"));
    assert!(!app.screen().shows("Add health-check telemetry"));

    // Chats need an agent: with none added, the new chat says where to add one, and sending
    // starts no chat.
    app.press("id:sidebar-chats-1").unwrap();
    app.wait_for("Chat with an agent in my-service").unwrap();
    app.wait_for("id:chat-new-no-agents").unwrap();
    assert!(app.screen().matches("id:chat-new-add-agent").unwrap());
    app.type_text("id:chat-composer-input", "Hello there")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for("Add an agent in Settings \u{203a} Providers to start a chat")
        .unwrap();
    assert!(!app.screen().matches("role:button[Hello there]").unwrap());

    // Workflows overview inherits built-in catalog workflows with zero fake runs or demo items.
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("my-service · 2 workflows · 0 running")
        .unwrap();
    assert!(app.screen().shows("Fix issue"));
    assert!(app.screen().shows("Review a pull request"));
    assert!(app.screen().shows("Built-in"));
    assert!(!app.screen().shows("Docs refresh"));
    assert!(!app.screen().shows("Security audit"));

    // Project Settings for the real project has no fake repo, rules, or secrets,
    // and shows the built-in catalog workflows.
    assert!(
        !app.screen()
            .matches("id:sidebar-project-settings-1")
            .unwrap()
    );
    app.press_key("mod+shift+,").unwrap();
    app.wait_for("my-service · Issues & intake").unwrap();
    assert!(app.window_state("project-settings").unwrap().is_none());
    assert!(app.screen().shows(
        "No intake rules configured yet. Add a rule to route labeled issues to a workflow."
    ));
    assert!(!app.screen().shows("acme/my-service"));

    app.press("id:ps-tab-workflows").unwrap();
    app.wait_for("builtin/workflows/fix-issue.yaml · 5 steps · Built-in")
        .unwrap();
    assert!(!app.screen().shows(".agents/bruk/workflows/fix-issue.yaml"));

    app.press("id:ps-tab-environment").unwrap();
    app.wait_for("No project environment variables configured.")
        .unwrap();
    assert!(!app.screen().shows("STAGING_API_TOKEN"));

    app.press("id:ps-tab-providers").unwrap();
    app.wait_for("Choose which provider this project uses by default.")
        .unwrap();
    assert!(!app.screen().shows("OpenRouter"));
    assert!(!app.screen().shows("Codex"));
    assert!(!app.screen().matches("role:button[Codex]").unwrap());
}

// ---- Long text in the window's frame (BRUK-237) -------------------------------------------------

/// A project name too long for one line of the sidebar or the Dashboard's project filter.
const LONG_PROJECT_NAME: &str = "payments-platform-billing-and-invoicing-service";

/// Registers `LONG_PROJECT_NAME` and `ledger` in a database in `temp`, with the sidebar compact
/// when `compact` says so, and starts the app on it.
fn start_with_a_long_project_name(temp: &TempDir, compact: bool) -> nsh_testing::Headless {
    let db_path = temp.path().join("factory.db");
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    for name in [LONG_PROJECT_NAME, "ledger"] {
        let dir = temp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        db.register_project(name, &dir, "main", "").unwrap();
    }
    let mut prefs = db
        .load_preferences()
        .unwrap()
        .unwrap_or_else(factory_core::AppPreferences::empty);
    prefs.appearance.compact_sidebar = compact;
    db.save_preferences(&prefs).unwrap();
    drop(db);
    start_with_db(db_path)
}

/// A long project name is cut with an ellipsis at the sidebar's edge, in its normal and compact
/// widths, while a short one keeps to one line, uncut; the rows under it and their counts stay
/// inside the sidebar (BRUK-237).
#[test]
fn a_long_project_name_is_cut_inside_the_sidebar() {
    use nsh_core::EllipsizeMode;

    for (compact, width) in [(false, 210.0), (true, 188.0)] {
        let temp = TempDir::new().unwrap();
        let app = start_with_a_long_project_name(&temp, compact);
        let layout = Layout::of(app.screen());
        let sidebar = "id:sidebar";
        assert_eq!(layout.edges(sidebar).width(), width, "compact: {compact}");

        let (row, name) = (
            "id:sidebar-project-1",
            format!("id:sidebar-project-1 >> text:{LONG_PROJECT_NAME}"),
        );
        layout.assert_truncated(&name, EllipsizeMode::Tail);
        layout.assert_inside(&name, row);
        layout.assert_inside(row, sidebar);
        layout.assert_one_line("id:sidebar-project-2 >> text:ledger");

        for entry in ["work-queue", "workflows", "chats", "run-history"] {
            layout.assert_inside(&format!("id:sidebar-{entry}-1"), sidebar);
        }
        layout.assert_inside("id:sidebar-work-queue-1-badge", "id:sidebar-work-queue-1");
    }
}

/// The Dashboard's project filter grows with a project's name only up to its widest, and cuts a
/// longer name with an ellipsis before its chevron, so the header's other controls keep their
/// places in the window (BRUK-237).
#[test]
fn the_dashboards_project_filter_cuts_a_long_project_name() {
    use nsh_core::EllipsizeMode;

    /// The widest the filter's button grows.
    const MAX_WIDTH: f32 = 220.0;
    let temp = TempDir::new().unwrap();
    let mut app = start_with_a_long_project_name(&temp, false);
    let (filter, header) = ("id:dashboard-project-filter", "id:app-header");

    let short = format!("{filter} >> text:All projects");
    let layout = Layout::of(app.screen());
    layout.assert_one_line(&short);
    assert!(layout.edges(filter).width() < MAX_WIDTH);

    app.press(filter).unwrap();
    app.press(&format!("role:option[{LONG_PROJECT_NAME}]"))
        .unwrap();
    let long = format!("{filter} >> text:{LONG_PROJECT_NAME}");
    app.wait_for(&long).unwrap();
    let layout = Layout::of(app.screen());
    let button = layout.edges(filter);
    assert!(
        (button.width() - MAX_WIDTH).abs() < 0.5,
        "{filter} is {button:?}"
    );
    layout.assert_truncated(&long, EllipsizeMode::Tail);
    layout.assert_inside(&long, filter);
    layout.assert_inside(filter, header);
    // The chevron, 13 points wide, after an 8-point gap and before the 11-point padding.
    assert!(
        layout.edges(&long).right + 8.0 + 13.0 <= button.right - 11.0 + 0.5,
        "{:?} leaves no room for the chevron in {button:?}",
        layout.edges(&long)
    );
}

/// In Demo Mode, a workflow's name too long for its row in the sidebar beside how many runs it has
/// going is cut with an ellipsis rather than wrapped, and the count stays whole. The Work queue
/// entry's tracker and count, GitHub · 5, fit beside Work queue in the normal sidebar; in the
/// compact one they're cut in their middle, so the count still shows, inside the row (BRUK-237).
#[test]
fn long_workflow_and_tracker_names_are_cut_inside_the_sidebars_rows() {
    use nsh_core::EllipsizeMode;

    for compact in [false, true] {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("factory.db");
        let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
        let mut prefs = factory_core::AppPreferences::empty();
        prefs.appearance.compact_sidebar = compact;
        db.save_preferences(&prefs).unwrap();
        drop(db);
        let app = start_with_demo_db(db_path);
        let layout = Layout::of(app.screen());

        let workflow = "id:sidebar-workflow-1-dependency-upgrade";
        let (name, running) = (
            format!("{workflow} >> text:Dependency upgrade"),
            format!("{workflow} >> text:1 running"),
        );
        layout.assert_truncated(&name, EllipsizeMode::Tail);
        layout.assert_one_line(&running);
        assert!(layout.edges(&name).right <= layout.edges(&running).left);
        layout.assert_inside(&running, workflow);
        layout.assert_inside(workflow, "id:sidebar");
        layout.assert_one_line("id:sidebar-workflow-1-release-prep >> text:Release prep");

        let (row, badge) = ("id:sidebar-work-queue-1", "id:sidebar-work-queue-1-badge");
        assert!(
            app.screen()
                .matches(&format!("{row} >> text:GitHub \u{b7} 5"))
                .unwrap()
        );
        if compact {
            layout.assert_truncated(badge, EllipsizeMode::Middle);
        } else {
            layout.assert_one_line(badge);
        }
        layout.assert_inside(badge, row);
        layout.assert_inside(row, "id:sidebar");
        layout.assert_one_line(&format!("{row} >> text:Work queue"));
    }
}
