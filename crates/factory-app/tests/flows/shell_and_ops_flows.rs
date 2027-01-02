//! Headless Native Shell UI tests for the Dashboard, Inbox, Menus, and empty states.
//!
//! These run with the build's own flags; flows behind the `machines` flag live in
//! `machines_flows.rs`.

mod dashboard;

use factory_flags::Flag;
use tempfile::TempDir;

#[allow(unused_imports)]
use crate::common::*;

/// A wait that fails just after a press whose view has gone from the screen says so, naming the
/// press, as a press the app drew its view away from as it was sent would leave it (BRUK-253).
#[test]
fn a_wait_that_fails_after_a_press_whose_view_has_gone_names_the_press() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));

    // Add a Project leaves the Dashboard, and its button with it.
    app.press("id:dashboard-empty-register-project").unwrap();
    app.wait_for("Add a project").unwrap();
    let failure = app
        .wait_for_within("Nothing shows this", std::time::Duration::from_millis(100))
        .unwrap_err();
    assert!(
        failure.starts_with("`Nothing shows this` showing never happened in 100 ms"),
        "{failure}"
    );
    assert!(
        failure.contains(
            "The last step that acted, press(\"id:dashboard-empty-register-project\"), went to a \
             view the app took away as the step went: `id:dashboard-empty-register-project` \
             matches nothing now."
        ),
        "{failure}"
    );

    // A wait for something else than the screen says so too.
    let failure = app
        .poll_until("nothing", std::time::Duration::from_millis(100), |_| false)
        .unwrap_err();
    assert!(
        failure.starts_with("nothing never happened in 100 ms"),
        "{failure}"
    );
    assert!(
        failure.contains("press(\"id:dashboard-empty-register-project\")"),
        "{failure}"
    );
}

/// A wait that fails after a press whose view is still on screen, as with an app too slow to show
/// what the test waits for, says nothing of the press.
#[test]
fn a_wait_that_fails_after_a_press_whose_view_stays_says_nothing_of_the_press() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));

    app.press("id:sidebar-inbox-btn").unwrap();
    let failure = app
        .wait_for_within("Nothing shows this", std::time::Duration::from_millis(100))
        .unwrap_err();
    assert!(
        failure.starts_with("`Nothing shows this` showing never happened"),
        "{failure}"
    );
    assert!(!failure.contains("The last step that acted"), "{failure}");
}

#[test]
fn the_sidebar_toggle_works_from_the_keyboard_and_reports_its_state() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));
    let toggle = "role:button[Toggle Sidebar]";
    let expanded = |app: &App| app.screen().accessibility_state(toggle).unwrap().expanded;
    assert_eq!(expanded(&app), Some(true));
    assert!(app.screen().selected("id:sidebar-dashboard-btn").unwrap());
    app.press_key("tab").unwrap();
    app.press_key("space").unwrap();
    assert_eq!(expanded(&app), Some(false));
    assert!(!app.screen().matches("id:sidebar").unwrap());
    app.press_key("space").unwrap();
    assert_eq!(expanded(&app), Some(true));
    app.press("id:sidebar-inbox-btn").unwrap();
    assert!(app.screen().selected("id:sidebar-inbox-btn").unwrap());
    assert!(!app.screen().selected("id:sidebar-dashboard-btn").unwrap());
}

#[test]
fn sidebar_size_updates_open_windows_and_keeps_compact_navigation_usable() {
    use factory_ui_kit::sidebar::SidebarSize;
    use nsh_core::{
        ViewKind,
        element::on_host_event,
        prelude::{effect, global},
    };

    let temp = TempDir::new().unwrap();
    let path = temp.path().join("factory.db");
    let mut prefs = factory_core::AppPreferences::empty();
    prefs.appearance.compact_sidebar = true;
    prefs.demo_mode = true;
    factory_core::ProjectDatabase::open(&path)
        .unwrap()
        .save_preferences(&prefs)
        .unwrap();
    let mut app = start_window(
        factory_app::root_with_db_path_and_path_env(path, Default::default()),
        || {
            // The effect owns the listener for the life of this test engine.
            effect(|| {
                on_host_event("sidebar-size", |value| {
                    global::<SidebarSize>().set(match value.as_str().unwrap() {
                        "small" => SidebarSize::Small,
                        "large" => SidebarSize::Large,
                        _ => SidebarSize::Medium,
                    });
                })
            });
        },
    );
    app.wait_for("id:sidebar-work-queue-1").unwrap();
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-appearance").unwrap();
    let dashboard = "id:sidebar-dashboard-btn";
    let appearance = "id:prefs-tab-appearance";
    let icon_width = |app: &App, row: &str| {
        let row = app.screen().id(row).unwrap();
        let nodes = app.screen().layout_nodes();
        let icon = nodes
            .iter()
            .find(|n| n.parent == row && matches!(n.kind, ViewKind::Canvas | ViewKind::Image))
            .unwrap();
        assert_eq!(icon.bounds.size.width, icon.bounds.size.height);
        icon.bounds.size.width.0
    };
    assert_eq!(icon_width(&app, dashboard), 15.0);
    let tree = app.screen().id("id:sidebar-project-tree").unwrap();
    let project = "id:sidebar-project-1";
    let toggle = "role:button[Toggle Sidebar]";
    let medium = Layout::of(app.screen()).edges(project).height();
    let toolbar_icon = icon_width(&app, toggle);
    for (size, main, settings, height) in [
        ("small", 12.0, 16.0, 29.0),
        ("large", 18.0, 24.0, 41.0),
        ("medium", 15.0, 20.0, 35.0),
    ] {
        app.send_host_event("sidebar-size", size.into()).unwrap();
        app.wait_until_idle().unwrap();
        assert_eq!(icon_width(&app, dashboard), main);
        assert_eq!(icon_width(&app, appearance), settings);
        assert_eq!(icon_width(&app, toggle), toolbar_icon);
        assert_eq!(app.screen().id("id:sidebar-project-tree").unwrap(), tree);
        assert!(app.screen().selected(appearance).unwrap());
        let layout = Layout::of(app.screen());
        assert_eq!(layout.edges("id:sidebar").width(), 188.0);
        assert_eq!(layout.edges(dashboard).height(), height);
        assert_eq!(
            layout.edges(project).height().total_cmp(&medium),
            main.total_cmp(&15.0)
        );
        layout.assert_one_line("id:prefs-tab-appearance >> text:Appearance");
        layout.assert_one_line("id:sidebar-work-queue-1 >> text:Work queue");
        layout.assert_inside("id:sidebar-work-queue-1-badge", "id:sidebar-work-queue-1");
        let workflow = "id:sidebar-workflow-1-dependency-upgrade";
        let running = format!("{workflow} >> text:1 active");
        layout.assert_one_line(&running);
        layout.assert_inside(&running, workflow);
    }
}

#[test]
fn the_project_tree_is_one_tab_stop_between_register_and_the_dashboard() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    assert!(app.screen().matches("role:tree[Projects]").unwrap());
    // Toggle a project twice to focus its disclosure, with all its children showing.
    app.press("role:treeitem[api-gateway]").unwrap();
    app.press_key("right").unwrap();
    app.wait_for("role:treeitem[Work queue]").unwrap();
    let first = "id:dashboard-live-request-req-8f2c";
    app.assert_focus_after("tab", first);
    app.press_key("space").unwrap();
    app.wait_for("id:inbox-allow-once").unwrap();
    assert!(app.screen().selected("id:inbox-row-req-8f2c").unwrap());
    app.press_key("mod+shift+d").unwrap();
    app.wait_for(first).unwrap();

    // Back through the tree, and one more stop to the independent Register button.
    app.press_key("shift+tab").unwrap();
    app.press_key("home").unwrap();
    app.press_key("left").unwrap();
    assert!(!app.screen().matches("role:treeitem[Work queue]").unwrap());
    app.press_key("shift+tab").unwrap();
    app.press_key("space").unwrap();
    app.wait_for("Add a project").unwrap();
}

#[test]
fn project_tree_arrows_browse_visible_rows_and_return_opens_the_destination() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    let project = "role:treeitem[api-gateway]";
    let workspace = "role:treeitem[Workspace]";
    let queue = "role:treeitem[Work queue]";
    let expanded = |app: &App| app.screen().accessibility_state(project).unwrap().expanded;
    assert_eq!(app.screen().accessibility_level(project).unwrap(), Some(1));
    assert_eq!(app.screen().accessibility_level(queue).unwrap(), Some(2));
    assert_eq!(expanded(&app), Some(true));
    app.press(project).unwrap();
    assert_eq!(expanded(&app), Some(false));
    assert!(!app.screen().matches(queue).unwrap());
    app.press_key("down").unwrap();
    assert!(
        app.screen()
            .selected("role:treeitem[marketing-site]")
            .unwrap()
    );
    app.press_key("up").unwrap();
    app.press_key("right").unwrap();
    assert!(app.screen().selected(project).unwrap());
    assert_eq!(expanded(&app), Some(true));
    app.press_key("right").unwrap();
    assert!(app.screen().selected(workspace).unwrap());
    app.press_key("down").unwrap();
    assert!(app.screen().selected(queue).unwrap());
    assert!(app.screen().selected("id:sidebar-dashboard-btn").unwrap());
    app.press_key("enter").unwrap();
    app.wait_for("Agent slots").unwrap();
    assert!(!app.screen().selected("id:sidebar-dashboard-btn").unwrap());
    app.press_key("left").unwrap();
    assert!(app.screen().selected(project).unwrap());
    app.press_key("space").unwrap();
    assert_eq!(expanded(&app), Some(false));
    app.press_key("end").unwrap();
    assert!(app.screen().selected("role:treeitem[mobile-app]").unwrap());
    app.press_key("home").unwrap();
    assert!(app.screen().selected(project).unwrap());
}

#[test]
fn the_project_tree_keeps_workspaces_and_workflows_keyboard_accessible() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    assert!(
        app.screen()
            .selected("role:treeitem[Release prep]")
            .unwrap()
    );
    app.press_key("left").unwrap();
    app.press_key("right").unwrap();
    assert!(app.screen().selected("role:treeitem[Workspace]").unwrap());
    app.press_key("enter").unwrap();
    app.wait_for("id:workspace-project-settings").unwrap();
    app.press_key("r").unwrap();
    app.press_key("e").unwrap();
    assert!(
        app.screen()
            .selected("role:treeitem[Release prep]")
            .unwrap()
    );
    app.press_key("enter").unwrap();
    app.wait_for("id:wf-header-stop").unwrap();
}

#[test]
fn the_welcome_page_opens_demo_mode_with_accessible_chart_and_table_data() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));
    assert!(!app.screen().matches("id:dashboard-project-filter").unwrap());
    assert!(!app.screen().matches("id:dashboard-live").unwrap());
    assert!(!app.screen().shows("Usage and history"));
    assert!(!app.screen().matches("role:tree[Projects]").unwrap());
    app.press("id:dashboard-empty-demo").unwrap();
    app.wait_for("id:dashboard-activity").unwrap();
    assert!(app.screen().matches("id:dashboard-project-filter").unwrap());
    let chart = "role:image[Token usage by period and project]";
    let value = |app: &App| {
        app.screen()
            .accessibility(Some(chart))
            .unwrap()
            .unwrap()
            .value
            .unwrap()
    };
    let total = value(&app);
    let tokens: u64 = total.split_whitespace().next().unwrap().parse().unwrap();
    assert!(tokens > 0);
    assert!(app.screen().shows(&factory_storage::format_tokens(tokens)));
    app.tab_to(chart);
    app.press_key("home").unwrap();
    let monday = value(&app);
    assert!(monday.starts_with("Mon, "));
    let api_tokens = monday
        .split(", ")
        .find_map(|part| part.strip_prefix("api-gateway "))
        .unwrap_or("0");
    app.press_key("right").unwrap();
    assert!(value(&app).starts_with("Tue, "));
    app.press_key("escape").unwrap();
    assert_eq!(value(&app), total);
    let toggle = "role:button[Token usage table]";
    let pressed = |app: &App| app.screen().accessibility_state(toggle).unwrap().pressed;
    assert_eq!(pressed(&app), Some(nsh_core::Checked::False));
    app.tab_to(toggle);
    app.press_key("space").unwrap();
    assert_eq!(pressed(&app), Some(nsh_core::Checked::True));
    let table = "role:table[Token usage by period and project]";
    assert!(app.screen().matches(table).unwrap());
    assert_eq!(
        app.screen().count(&format!("{table} >> role:row")).unwrap(),
        8
    );
    assert!(
        app.screen()
            .matches(&format!("{table} >> role:cell[Mon]"))
            .unwrap()
    );
    assert!(
        app.screen()
            .matches(&format!("{table} >> role:columnheader[api-gateway]"))
            .unwrap()
    );
    assert!(
        app.screen()
            .matches(&format!(
                "{table} >> label:Mon, api-gateway, {api_tokens} tokens"
            ))
            .unwrap()
    );
    app.press_key("space").unwrap();
    assert_eq!(pressed(&app), Some(nsh_core::Checked::False));
    assert!(!app.screen().matches(table).unwrap());
}

#[test]
fn the_dashboard_stacks_cards_in_a_narrow_window_and_unstacks_when_resized() {
    use nsh_core::prelude::{Size, px};

    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.set_environment("dark appearance", |env| {
        env.color_scheme = nsh_core::platform::ColorScheme::Dark;
    })
    .unwrap();
    app.set_viewport(Size::new(px(960.0), px(640.0))).unwrap();
    assert!(app.screen().shows("Claude"));
    assert!(
        app.screen()
            .matches("id:dashboard-tokens-legend-0")
            .unwrap()
    );
    let layout = Layout::of(app.screen());
    let live = "id:dashboard-live";
    layout.assert_within_sides(live, "id:dashboard");
    layout.assert_inside("id:dashboard-live-request-req-vitest", live);
    layout.assert_inside("id:dashboard-live-request-req-71d0", live);
    assert!(layout.edges(live).bottom <= layout.edges("id:dashboard-activity").top);
    let activity = layout.edges("id:dashboard-activity");
    let usage = layout.edges("id:dashboard-usage");
    assert!(usage.top >= activity.bottom);
    for card in ["id:dashboard-tokens-per-day", "id:dashboard-projects"] {
        assert_eq!(layout.edges(card).width(), activity.width(), "{card}");
        layout.assert_within_sides(card, "id:dashboard");
    }
    layout.assert_within_sides("id:dashboard-project-0-cost", "id:dashboard-projects");

    app.set_environment("light appearance", |env| {
        env.color_scheme = nsh_core::platform::ColorScheme::Light;
    })
    .unwrap();
    app.set_viewport(Size::new(px(1440.0), px(920.0))).unwrap();
    assert!(app.screen().shows("Claude"));
    let layout = Layout::of(app.screen());
    let activity = layout.edges("id:dashboard-activity");
    let usage = layout.edges("id:dashboard-usage");
    assert!(usage.left >= activity.right);
    assert!(layout.edges("id:dashboard-projects").width() < usage.right - activity.left);
}

#[test]
fn dashboard_project_grid_retains_keyboard_selection_when_filtered_and_restored() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    let grid = "role:grid[Projects worked on]";
    let selected = |app: &App| {
        let grid = app.screen().accessibility(Some(grid)).unwrap().unwrap();
        grid.children
            .into_iter()
            .find(|row| row.selected)
            .and_then(|row| {
                row.children
                    .into_iter()
                    .find_map(|cell| cell.name.split_once(" · ").map(|(name, _)| name.to_owned()))
            })
    };
    assert_eq!(
        app.screen()
            .count(&format!("{grid} >> role:columnheader"))
            .unwrap(),
        7
    );
    let project = "marketing-site";
    let dates = app
        .screen()
        .texts()
        .into_iter()
        .find_map(|t| t.strip_prefix("All projects · "))
        .unwrap()
        .to_owned();
    assert!(dates.starts_with("Mon "));
    let all = format!("All projects · {dates}");
    let other = format!("{grid} >> role:cell[api-gateway · GitHub]");
    app.tab_to(grid);
    let steps = app.move_to(grid, "down", project, 50, selected).unwrap();
    assert!(steps > 0, "expected a change of selection");
    assert!(app.screen().shows(&all));
    assert!(app.screen().matches(&other).unwrap());
    app.press_key("enter").unwrap();
    app.wait_for(&format!("{project} · {dates}")).unwrap();
    assert!(!app.screen().matches(&other).unwrap());
    assert_eq!(selected(&app).as_deref(), Some(project));
    app.press_key("enter").unwrap();
    app.wait_for(&all).unwrap();
    assert!(app.screen().matches(&other).unwrap());
    assert_eq!(selected(&app).as_deref(), Some(project));
}

#[test]
fn dashboard_landing_page_renders_reference_metrics_and_interactive_controls() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    let mut app = start_with_demo_db(db_path);

    // The usage card and the per-project legend count the same runs this week.
    assert!(app.screen().shows("Dashboard"));
    assert!(app.screen().shows("This week"));
    let total: u64 = (0..3)
        .map(|i| {
            let label = app
                .screen()
                .accessibility(Some(&format!("id:dashboard-tokens-legend-{i}")))
                .unwrap()
                .unwrap()
                .name;
            label
                .split_once(", ")
                .unwrap()
                .1
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<u64>()
                .unwrap()
        })
        .sum();
    assert!(total > 0);
    assert!(app.screen().shows(&factory_storage::format_tokens(total)));

    // Main sections and sample rows.
    assert!(app.screen().shows("Tokens per day"));
    assert!(app.screen().shows("Tokens by project"));
    assert!(app.screen().shows("Projects worked on"));
    assert!(app.screen().shows("Highest token runs & chats"));
    assert!(app.screen().shows("Fix issue #45"));
    assert!(app.screen().shows("Time agents waited on you"));
    assert!(app.screen().shows("Worth a look"));

    // Toggle Tokens per day between chart and table views.
    app.press("role:button[Token usage table]").unwrap();
    app.wait_for("Show chart").unwrap();
    assert!(app.screen().shows("Total"));
    app.press("role:button[Token usage table]").unwrap();
    app.wait_for("Show table").unwrap();

    // Step backward a week and switch granularity to Month.
    app.press("role:button[Previous period]").unwrap();
    app.wait_for("Last week").unwrap();
    assert!(!app.screen().shows("Fix issue #45"));

    let pressed = |app: &App, label: &str| {
        app.screen()
            .accessibility_state(&format!("role:button[{label}]"))
            .unwrap()
            .pressed
    };
    assert_eq!(pressed(&app, "Week"), Some(nsh_core::Checked::True));
    app.press("role:button[Month]").unwrap();
    app.wait_for(&chrono::Local::now().format("%B %Y").to_string())
        .unwrap();
    assert_eq!(pressed(&app, "Month"), Some(nsh_core::Checked::True));
    assert_eq!(pressed(&app, "Week"), Some(nsh_core::Checked::False));

    // Filter dashboard by clicking a project row in "Projects worked on".
    app.press("role:button[Week]").unwrap();
    app.wait_for("This week").unwrap();
    app.press("role:grid[Projects worked on] >> text:api-gateway")
        .unwrap();
    assert!(
        !app.screen()
            .matches("role:grid[Projects worked on] >> text:marketing-site")
            .unwrap()
    );
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.starts_with("api-gateway · Mon "))
    );
    assert!(app.screen().shows("Fix issue #45"));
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
            work_key: None,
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
    assert!(app.screen().shows("No token usage in this period"));
    assert!(!app.screen().matches("id:dashboard-token-chart").unwrap());

    // Even with no active projects or usage this week, last week's totals
    // must still be reachable, including the individual project's column.
    app.press("role:button[Register Project]").unwrap();
    app.open_alert("id:register-tracked-project-1-archive");
    app.choose_alert("Archive Project");
    app.wait_for("id:register-archived-project-1-restore")
        .unwrap();
    app.press("id:sidebar-dashboard-btn").unwrap();
    app.press("role:button[Previous period]").unwrap();
    app.wait_for("Last week").unwrap();
    assert!(app.screen().shows(RUN));
    app.wait_for("id:dashboard-token-chart").unwrap();
    app.press("role:button[Token usage table]").unwrap();
    app.wait_for("role:columnheader[billing-api]").unwrap();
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
    app.wait_for("4 agents waiting · oldest 25 min · 4 still working")
        .unwrap();
}

#[test]
fn registers_project_in_sqlite_and_reloads_on_restart() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("Bruk").join("bruk.db");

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
    reopened.press("id:sidebar-project-1").unwrap();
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

// In either mode, Modules shows the host's built-ins and the local package controls.
fn check_loaded_modules(app: &mut App) {
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for("id:prefs-module-row-bruk-github").unwrap();
    app.wait_for("Requested access").unwrap();
    assert!(app.shows("api.github.com"));
    assert!(app.shows("Install a module's ZIP or the module.json in its folder. Rescan to find manual changes in modules/external. Manage agents in Providers."));
    assert!(app.screen().enabled("id:prefs-module-rescan").unwrap());
    assert!(app.screen().enabled("id:prefs-module-install").unwrap());
    assert!(!app.screen().shows("GitHub Issues & Pull Requests"));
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
        open_provider_settings(&mut app);
        app.wait_for("jonathan@garbee.me · Max").unwrap();
        assert!(app.window_state("preferences").unwrap().is_some());

        // Providers lists the agents only, each with what its last check found, Claude selected.
        assert!(app.screen().shows("jonathan@garbee.me · Pro"));
        assert!(
            !app.screen()
                .matches("id:prefs-content >> text:OpenRouter")
                .unwrap()
        );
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
        app.press("role:radio[Dark]").unwrap();

        app.press("id:prefs-tab-general").unwrap();
        app.wait_for("Default landing view").unwrap();

        check_loaded_modules(&mut app);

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
        open_provider_settings(&mut real_app);
        real_app.wait_for("No agents yet").unwrap();
        assert!(!real_app.screen().shows("Acme team"));
        assert!(
            !real_app
                .screen()
                .matches("id:prefs-content >> text:OpenRouter")
                .unwrap()
        );

        real_app.press("id:prefs-tab-appearance").unwrap();
        real_app.wait_for("Log & code font size").unwrap();
        real_app.press("role:radio[Dark]").unwrap();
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
    open_provider_settings(&mut reopened);
    reopened.wait_for("No agents yet").unwrap();
    assert!(!reopened.screen().shows("Acme team"));
}

#[test]
fn settings_starts_on_general_and_configure_providers_opens_providers() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));
    app.press_key("mod+,").unwrap();
    app.wait_for("Default landing view").unwrap();
    assert!(app.screen().selected("id:prefs-tab-general").unwrap());
    app.press_window_close("preferences").unwrap();

    app.press("id:dashboard-empty-providers").unwrap();
    app.wait_for("No agents yet").unwrap();
    assert!(app.screen().selected("id:prefs-tab-providers").unwrap());
}

#[test]
fn preferences_opens_centred_on_the_main_window_and_escape_closes_it() {
    // Preferences is a window of its own rather than a dialog attached to the main window
    // (BRUK-205), and still opens over the middle of it and closes on Escape.
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));
    let draggable = watch_title_bar(&mut app, "preferences-title-bar");
    app.press_key("mod+,").unwrap();
    app.wait_for("Default landing view").unwrap();

    draggable();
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

/// Escape closes what's in front: an open calendar before Preferences, whose draft stays, and then
/// Preferences at once, from a field being typed in too rather than only leaving the field.
#[test]
fn escape_closes_a_calendar_before_preferences_and_preferences_from_a_field() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-secrets").unwrap();
    app.press("id:prefs-tab-secrets").unwrap();
    app.wait_for("id:prefs-secrets-add-app-btn").unwrap();
    app.press("id:prefs-secrets-add-app-btn").unwrap();
    app.wait_for("id:prefs-secrets-app-name-input").unwrap();
    app.type_text("id:prefs-secrets-app-name-input", "DRAFT")
        .unwrap();

    app.press("id:prefs-secrets-app-expiry").unwrap();
    app.wait_for("label:Next month").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("label:Next month", std::time::Duration::from_secs(10))
        .unwrap();
    assert!(app.window_state("preferences").unwrap().is_some());
    let name = app.screen().input_text("id:prefs-secrets-app-name-input");
    assert_eq!(name.unwrap(), Some("DRAFT"));

    // Typing puts the focus in the field.
    app.type_text("id:prefs-secrets-app-name-input", "_TOKEN")
        .unwrap();
    app.press_key("escape").unwrap();
    assert!(app.window_state("preferences").unwrap().is_none());
}

/// Clicking Bruk in the Dock, and what opens a page of the main window from another one, bring the
/// main window forward. nsh does neither by itself.
#[test]
fn the_dock_and_the_pages_menu_items_bring_the_main_window_forward() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));
    let focused = |app: &mut App, id: &str| app.window_state(id).unwrap().unwrap().focused;
    let preferences_in_front = |app: &mut App| {
        if app.window_state("preferences").unwrap().is_some() {
            app.press_window_close("preferences").unwrap();
        }
        app.press_key("mod+,").unwrap();
        app.wait_for("id:prefs-surface").unwrap();
        assert!(focused(app, "preferences") && !focused(app, "main"));
    };
    assert!(focused(&mut app, "main"));

    preferences_in_front(&mut app);
    app.reopen().unwrap();
    assert!(focused(&mut app, "main"));

    // Window › Inbox (⌘I).
    preferences_in_front(&mut app);
    app.press_key("mod+i").unwrap();
    assert!(focused(&mut app, "main"));

    // View › Command Palette (⌘K): its keys then go to it, so Escape closes it and not Preferences.
    preferences_in_front(&mut app);
    app.press_key("mod+k").unwrap();
    app.wait_for("id:command-palette").unwrap();
    assert!(focused(&mut app, "main"));
    app.press_key("escape").unwrap();
    assert!(!app.screen().matches("id:command-palette").unwrap());
    assert!(app.window_state("preferences").unwrap().is_some());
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

    let draggable = watch_title_bar(&mut app, "licenses-title-bar");
    // Bruk › Licenses…, which the command palette offers too, as it does the menus' commands.
    app.press_key("mod+k").unwrap();
    app.wait_for("label:Search commands").unwrap();
    app.type_text("label:Search commands", "acknowledgements")
        .unwrap();
    app.wait_for("Licenses…").unwrap();
    app.press("id:palette-licenses").unwrap();
    app.wait_for("Atkinson Hyperlegible Next and Atkinson Hyperlegible Mono")
        .unwrap();
    assert!(app.window_state("licenses").unwrap().is_some());

    draggable();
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
    app.wait_for("label:Search commands").unwrap();
    app.type_text("label:Search commands", "licenses").unwrap();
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
    app.wait_for("label:Search commands").unwrap();
    app.type_text("label:Search commands", "licenses").unwrap();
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
    app.wait_for("Work items processed").unwrap();

    // View › Hide Sidebar / Show Sidebar (⌃⌘S).
    assert!(app.screen().shows("Projects"));
    app.press_key("ctrl+cmd+s").unwrap();
    assert!(!app.screen().shows("Projects"));
    app.press_key("ctrl+cmd+s").unwrap();
    app.wait_for("Projects").unwrap();

    // App › Settings… (⌘,) and File › Close Window (⌘W) closes Preferences when focused.
    app.press_key("mod+,").unwrap();
    app.wait_for("Default landing view").unwrap();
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
        assert!(app.screen().shows("Work items processed"));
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

/// Writes `.agents/bruk/workflows/tag.yaml` into `root`: Tag, one shell step that asks for nothing.
fn project_with_a_tag_workflow(root: &std::path::Path) {
    let workflows = root.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    std::fs::write(
        workflows.join("tag.yaml"),
        r##"id: tag
meta: {bruk: {name: Tag}}
description: Tags a release
initial: Tag
states:
  Tag:
    invoke: {id: tag, src: bruk.shell, input: {command: echo tagged}, onDone: {target: done}}
  done: {type: final}
"##,
    )
    .unwrap();
}

/// Leaves project 1's Run history for its Work queue.
fn leave_the_run_history(app: &mut App) {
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
        app.wait_for("id:runs-row-1-status >> text:Done").unwrap();
        assert!(!app.screen().matches("id:workspace-runs-summary").unwrap());
        leave_the_run_history(&mut app);
        app.press("id:sidebar-run-history-1").unwrap();
        app.wait_for("id:runs-row-1").unwrap();
        leave_the_run_history(&mut app);
        app.press_key("mod+y").unwrap();
        app.wait_for("id:runs-row-1").unwrap();
        leave_the_run_history(&mut app);
        app.press_key("mod+k").unwrap();
        app.wait_for("label:Search commands").unwrap();
        app.type_text("label:Search commands", "run history")
            .unwrap();
        app.wait_for("Go to Run History").unwrap();
        app.press("Go to Run History").unwrap();
        app.wait_for("id:runs-row-1").unwrap();
        // The run opens from there.
        app.press("id:runs-row-1").unwrap();
        app.wait_for("id:rp-state").unwrap();
        assert!(
            crate::run_page::activity::name(&app, "id:app-header-subtitle").ends_with(" · Run #1")
        );

        // Settings › General offers the Workspace as the landing view.
        app.press_key("mod+,").unwrap();
        app.wait_for("id:prefs-tab-general").unwrap();
        app.press("id:prefs-tab-general").unwrap();
        app.wait_for("Default landing view").unwrap();
        app.press("role:radio[Workspace]").unwrap();
    }

    // Bruk then opens on the project's Workspace page, listing the run SQLite saved.
    let mut app = start_with_db(db_path);
    app.wait_for("id:workspace-runs-summary").unwrap();
    app.wait_for("id:workspace-run-row-1 >> text:Done").unwrap();
    assert!(app.screen().matches("id:workspace-workflow-tag").unwrap());
}

#[test]
fn menubar_popover_dismisses_on_escape_or_blur_and_open_inbox_focuses_main() {
    let temp = TempDir::new().unwrap();
    for action in ["escape", "blur", "open"] {
        let db = temp.path().join(format!("{action}.db"));
        enable_demo_mode_in_db(&db);
        let mut app = start_menubar_popover(db);
        app.wait_for("id:menubar-open-inbox").unwrap();
        assert!(
            app.window_state("menubar-popover")
                .unwrap()
                .unwrap()
                .focused
        );
        match action {
            "escape" => app.press_key("escape").unwrap(),
            "blur" => app.press("id:sidebar-dashboard-btn").unwrap(),
            _ => app.press("id:menubar-open-inbox").unwrap(),
        }
        app.wait_until_idle().unwrap();
        assert!(app.window_state("menubar-popover").unwrap().is_none());
        assert!(app.window_state("main").unwrap().unwrap().focused);
        assert_eq!(
            app.screen().matches("id:inbox-list").unwrap(),
            action == "open"
        );
    }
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

    // Snooze Notifications from the popover footer.
    app.press("id:menubar-snooze-notifications").unwrap();
    app.wait_for("Snoozed (60 min) — Resume").unwrap();

    // Clicking "Answer..." on the Claude question closes the popover and switches
    // the primary window to Inbox focused directly on that request.
    app.press("id:menubar-action-req-5a19").unwrap();
    app.wait_for("4 agents waiting · oldest 25 min · 4 still working")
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
            .shows("Always Allow adds this rule to the Dependency upgrade workflow")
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
    app.tab_to("id:inbox-waiting-rules-btn");
    app.press_key("space").unwrap();
    assert_eq!(
        app.screen()
            .accessibility_state("id:inbox-waiting-rules-btn")
            .unwrap()
            .expanded,
        Some(true)
    );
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
    app.wait_for("4 agents waiting · oldest 25 min · 4 still working")
        .unwrap();
    assert!(app.screen().shows("Answered today · 7"));

    // Filter to Questions and answer Claude's question.
    app.press("id:inbox-filter-questions").unwrap();
    app.wait_for("Which pricing page should the comparison table link to?")
        .unwrap();
    app.press("id:inbox-question-opt-enterprise").unwrap();
    app.press("id:inbox-send-answer").unwrap();
    app.wait_for("3 agents waiting · oldest 25 min · 5 still working")
        .unwrap();

    // Switch back to All, approve the Review gate, and inspect Answered today.
    app.press("id:inbox-filter-all").unwrap();
    app.press("id:inbox-row-req-71d0").unwrap();
    app.wait_for("role:button[Approve]").unwrap();
    assert!(app.screen().shows("src/auth/retry.ts"));
    app.press("id:inbox-approve-review").unwrap();
    app.wait_for("api-gateway · Run #41").unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for("2 agents waiting · oldest 25 min · 5 still working")
        .unwrap();

    // Expand Answered today and inspect a completed item.
    app.tab_to("id:inbox-answered-toggle");
    app.press_key("space").unwrap();
    assert_eq!(
        app.screen()
            .accessibility_state("id:inbox-answered-toggle")
            .unwrap()
            .expanded,
        Some(true)
    );
    app.wait_for("id:inbox-answered-row-req-71d0").unwrap();
    app.press("id:inbox-answered-row-req-71d0").unwrap();
    app.wait_for("Approved").unwrap();

    // Open the underlying run in the primary window, then return to Inbox via ⌘I.
    app.press("id:inbox-open-run").unwrap();
    app.wait_for("api-gateway · Run #41").unwrap();
    assert!(
        app.screen()
            .matches("id:run-footer-summary >> text:Succeeded")
            .unwrap()
    );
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
        app.screen().shows(
            "Explore sample projects and runs. You can turn off Demo Mode from the Bruk menu."
        )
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

    // Providers lists no agents. OpenRouter has its own module settings in the sidebar.
    open_provider_settings(&mut app);
    app.wait_for("No agents yet").unwrap();
    assert!(
        app.screen()
            .shows("Add an agent to run workflow steps and chats.")
    );
    assert!(
        app.screen()
            .matches("id:prefs-sidebar >> text:OpenRouter")
            .unwrap()
    );
    assert!(
        !app.screen()
            .matches("id:prefs-content >> text:OpenRouter")
            .unwrap()
    );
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

    check_loaded_modules(&mut app);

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

    // Chats need an agent: with none added, the new chat says where to add one, and so does its
    // composer, with Send disabled, and Return starts no chat (BRUK-266).
    app.press("id:sidebar-chats-1").unwrap();
    app.wait_for("Chat with an agent in my-service").unwrap();
    app.wait_for("id:chat-new-no-agents").unwrap();
    assert!(app.screen().matches("id:chat-new-add-agent").unwrap());
    app.type_text("id:chat-composer-input", "Hello there")
        .unwrap();
    let no_agent =
        "id:chat-send-refusal >> text:Add an agent in Settings \u{203a} Providers to start a chat.";
    app.wait_for(no_agent).unwrap();
    assert!(!app.screen().enabled("id:chat-send-btn").unwrap());
    assert!(
        app.screen()
            .matches("id:chat-send-fix >> text:Add an Agent")
            .unwrap()
    );
    app.submit("id:chat-composer-input").unwrap();
    assert!(app.screen().matches(no_agent).unwrap());
    assert!(!app.screen().matches("role:button[Hello there]").unwrap());

    // Workflows overview inherits built-in catalog workflows with zero fake runs or demo items.
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("my-service · 3 workflows · 0 running")
        .unwrap();
    assert!(app.screen().shows("Fix issue"));
    assert!(app.screen().shows("Review a pull request"));
    assert!(app.screen().matches("id:wfo-row-local-feature").unwrap());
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
    assert!(
        app.screen()
            .shows("No intakes yet. Add an intake to route issues or pull requests to a workflow.")
    );
    assert!(!app.screen().shows("acme/my-service"));

    app.press("id:ps-tab-workflows").unwrap();
    app.wait_for("builtin/workflows/fix-issue.yaml · 9 steps · Built-in")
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
fn start_with_a_long_project_name(temp: &TempDir, compact: bool) -> App {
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
            format!("{workflow} >> text:1 active"),
        );
        layout.assert_truncated(&name, EllipsizeMode::Tail);
        layout.assert_one_line(&running);
        assert!(layout.edges(&name).right <= layout.edges(&running).left);
        layout.assert_inside(&running, workflow);
        layout.assert_inside(workflow, "id:sidebar");
        // Release prep now has run #42's badge too.
        let release = "id:sidebar-workflow-1-release-prep";
        let label = format!("{release} >> text:Release prep");
        if compact {
            layout.assert_truncated(&label, EllipsizeMode::Tail);
        } else {
            layout.assert_one_line(&label);
        }
        layout.assert_one_line(&format!("{release} >> text:1 active"));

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

// ---- Long text on the Dashboard (BRUK-243) ------------------------------------------------------

/// The "Projects worked on" table's numeric columns, by the key of their test ids, with the width
/// each has while its row has room.
const PROJECT_TABLE_COLUMNS: [(&str, f32); 6] = [
    ("work-items", 128.0),
    ("prs", 84.0),
    ("runs", 56.0),
    ("chats", 56.0),
    ("succeeded", 92.0),
    ("cost", 76.0),
];

/// The selector of the row of "Projects worked on" that shows `project`.
fn project_table_row(app: &nsh_testing::Headless, project: &str) -> String {
    (0..)
        .map(|index| format!("id:dashboard-project-{index}"))
        .take_while(|row| app.screen().matches(row).unwrap())
        .find(|row| {
            app.screen()
                .matches(&format!("{row} >> {}", text_reading(project)))
                .unwrap()
        })
        .unwrap_or_else(|| panic!("no row of Projects worked on shows {project}"))
}

/// Asserts that `row` of "Projects worked on" lies inside the card with every column in it: the
/// project's name, then its source, whole, in the Project column, and each numeric cell under its
/// heading, on one line.
fn assert_project_row_inside_its_card(layout: &Layout, row: &str) {
    let card = "id:dashboard-projects";
    layout.assert_inside(row, card);
    let (project, name, source) = (
        format!("{row}-project"),
        format!("{row}-name"),
        format!("{row}-source"),
    );
    let heading = layout.edges("id:dashboard-projects-heading-project");
    assert_eq!(heading.left, layout.edges(&project).left, "{row}");
    assert_eq!(heading.right, layout.edges(&project).right, "{row}");
    layout.assert_inside(&name, &project);
    layout.assert_inside(&source, &project);
    layout.assert_one_line(&source);
    assert!(layout.edges(&name).right <= layout.edges(&source).left);
    let mut left = layout.edges(&project).right;
    for (key, _) in PROJECT_TABLE_COLUMNS {
        let (cell, heading) = (
            format!("{row}-{key}"),
            format!("id:dashboard-projects-heading-{key}"),
        );
        layout.assert_inside(&cell, card);
        let center = (layout.edges(&cell).top + layout.edges(&cell).bottom) / 2.0;
        assert!((layout.edges(row).top..=layout.edges(row).bottom).contains(&center));
        layout.assert_inside(&heading, card);
        layout.assert_one_line(&cell);
        let (cell, heading) = (layout.edges(&cell), layout.edges(&heading));
        assert_eq!(heading.left, cell.left, "{row} {key}");
        assert_eq!(heading.right, cell.right, "{row} {key}");
        assert!(cell.left >= left, "{row} {key}");
        left = cell.right;
    }
}

/// "Projects worked on" cuts a long project name with an ellipsis before its source, which stays
/// whole, in a window 1280 points wide, where its numeric columns keep their widths. At 1100
/// points they give up room, the Project column keeping its least width, and every column stays in
/// the card under its heading. A short name keeps to one line, uncut, at both widths (BRUK-243).
#[test]
fn a_long_project_name_is_cut_in_the_dashboards_projects_table() {
    use nsh_core::{
        EllipsizeMode,
        prelude::{Size, px},
    };

    let temp = TempDir::new().unwrap();
    let mut app = start_with_a_long_project_name(&temp, false);
    let (long, short) = (
        project_table_row(&app, LONG_PROJECT_NAME),
        project_table_row(&app, "ledger"),
    );
    assert!(
        app.screen()
            .matches(&format!("{long} >> {}", text_reading("\u{b7} Local")))
            .unwrap()
    );

    app.set_viewport(Size::new(px(1280.0), px(920.0))).unwrap();
    let layout = Layout::of(app.screen());
    for row in [&long, &short] {
        assert_project_row_inside_its_card(&layout, row);
    }
    layout.assert_truncated(&format!("{long}-name"), EllipsizeMode::Tail);
    layout.assert_one_line(&format!("{short}-name"));
    for (key, width) in PROJECT_TABLE_COLUMNS {
        assert_eq!(
            layout.edges(&format!("{long}-{key}")).width(),
            width,
            "{key}"
        );
        layout.assert_one_line(&format!("id:dashboard-projects-heading-{key}"));
    }

    // At 1100 points the numeric columns are narrower, and the Project column keeps its least
    // width.
    app.set_viewport(Size::new(px(1100.0), px(920.0))).unwrap();
    let layout = Layout::of(app.screen());
    for row in [&long, &short] {
        assert_project_row_inside_its_card(&layout, row);
    }
    layout.assert_truncated(&format!("{long}-name"), EllipsizeMode::Tail);
    layout.assert_one_line(&format!("{short}-name"));
    let project = layout.edges(&format!("{long}-project"));
    assert!(project.width() >= 140.0, "{project:?}");
    for (key, width) in PROJECT_TABLE_COLUMNS {
        let cell = layout.edges(&format!("{long}-{key}"));
        assert!(cell.width() < width, "{key}: {cell:?}");
    }
}

/// Six projects that used tokens in the period, more than fit on one line beside "Tokens per day".
const SIX_PROJECTS: [&str; 6] = [
    "api-gateway",
    "billing-service",
    "checkout-web",
    "data-pipeline",
    "design-system",
    "identity-provider",
];

/// With six projects that used tokens in the period, the "Tokens per day" legend goes on to more
/// lines in a window 1280 points wide, each entry whole, inside the card and clear of the title,
/// instead of running over it (BRUK-243).
#[test]
fn the_tokens_per_day_legend_stays_clear_of_its_title_with_six_projects() {
    use nsh_core::prelude::{Size, px};

    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    {
        let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
        let started_at = in_last_week();
        for (index, name) in SIX_PROJECTS.into_iter().enumerate() {
            let project = db
                .register_project(name, format!("/workspace/{name}"), "main", "")
                .unwrap();
            let run_number = index as u32 + 1;
            db.save_workflow_run(&factory_core::PersistedWorkflowRun {
                id: format!("run-{run_number}"),
                project_id: project.id,
                project_name: name.to_owned(),
                workflow_id: "fix-issue".to_owned(),
                workflow_name: "Fix issue".to_owned(),
                run_number,
                status: factory_core::RunExecutionState::Succeeded,
                provider: "Claude".to_owned(),
                work_key: None,
                branch_name: format!("agent/fix-issue-{run_number}"),
                total_tokens: 1_000_000 * u64::from(run_number),
                total_cost_micros: 1_000_000,
                duration_ms: 600_000,
                summary: "Fixed the issue".to_owned(),
                view: factory_core::WorkflowRunViewData::empty(name, "Fix issue"),
                started_at,
                finished_at: Some(started_at + 600),
            })
            .unwrap();
        }
    }
    let mut app = start_with_db(db_path);
    app.set_viewport(Size::new(px(1280.0), px(920.0))).unwrap();
    app.press("role:button[Previous period]").unwrap();
    app.wait_for("Last week").unwrap();
    let layout = Layout::of(app.screen());

    let (card, title, legend) = (
        "id:dashboard-tokens-per-day",
        "id:dashboard-tokens-per-day-title",
        "id:dashboard-tokens-legend",
    );
    layout.assert_one_line(title);
    layout.assert_inside(title, card);
    layout.assert_inside(legend, card);
    layout.assert_inside("role:button[Token usage table]", card);
    let title = layout.edges(title);
    for index in 0..SIX_PROJECTS.len() {
        let item = format!("id:dashboard-tokens-legend-{index}");
        layout.assert_inside(&item, legend);
        let item = layout.edges(&item);
        assert!(item.left >= title.right, "{item:?} runs over {title:?}");
    }
    for name in SIX_PROJECTS {
        layout.assert_one_line(&format!("{legend} >> {}", text_reading(name)));
    }
    // More than one line of entries.
    let (first, last) = (
        layout.edges("id:dashboard-tokens-legend-0"),
        layout.edges(&format!(
            "id:dashboard-tokens-legend-{}",
            SIX_PROJECTS.len() - 1
        )),
    );
    assert!(last.top >= first.bottom, "{last:?} is beside {first:?}");
}

/// The wait figures of "Time agents waited on you", by the key of their test ids.
const WAIT_FIGURES: [&str; 3] = ["median", "longest", "total"];

/// In Demo Mode the Dashboard's short values look as they did: the "Tokens per day" legend's three
/// entries keep to one line, uncut, beside the title; each row of "Projects worked on" shows its
/// name and source whole, with its numeric columns at their widths; and the wait figures keep to
/// one line, uncut, in their card, which with "Worth a look" stays inside the Dashboard
/// (BRUK-243).
#[test]
fn the_dashboards_short_values_keep_to_one_line_uncut() {
    let temp = TempDir::new().unwrap();
    let app = start_with_demo_db(temp.path().join("factory.db"));
    let layout = Layout::of(app.screen());

    let legend = "id:dashboard-tokens-legend";
    let title = layout.edges("id:dashboard-tokens-per-day-title");
    let first = layout.edges("id:dashboard-tokens-legend-0");
    for index in 0..3 {
        let item = format!("id:dashboard-tokens-legend-{index}");
        layout.assert_inside(&item, legend);
        let item = layout.edges(&item);
        assert_eq!(item.top, first.top, "{index}");
        assert!(item.left >= title.right);
    }
    for name in ["api-gateway", "marketing-site", "mobile-app"] {
        layout.assert_one_line(&format!("{legend} >> {}", text_reading(name)));
    }

    for project in ["api-gateway", "marketing-site", "mobile-app"] {
        let row = project_table_row(&app, project);
        assert_project_row_inside_its_card(&layout, &row);
        layout.assert_one_line(&format!("{row}-name"));
        for (key, width) in PROJECT_TABLE_COLUMNS {
            assert_eq!(
                layout.edges(&format!("{row}-{key}")).width(),
                width,
                "{key}"
            );
        }
    }

    let card = "id:dashboard-wait-time";
    for card in [card, "id:dashboard-worth-a-look"] {
        assert!(layout.edges(card).right <= layout.edges("id:dashboard").right);
    }
    for figure in WAIT_FIGURES {
        for part in ["value", "label"] {
            let text = format!("id:dashboard-wait-{figure}-{part}");
            layout.assert_one_line(&text);
            layout.assert_inside(&text, card);
        }
    }
}

/// In Demo Mode, in a window 1000 points wide, "Time agents waited on you" and "Worth a look" give
/// up room to stay inside the Dashboard, and the wait figures shrink inside their card, a label
/// too long for its room cut with an ellipsis (BRUK-243).
#[test]
fn the_wait_figures_shrink_inside_their_card_in_a_narrow_window() {
    use nsh_core::{
        EllipsizeMode,
        prelude::{Size, px},
    };

    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.set_viewport(Size::new(px(900.0), px(920.0))).unwrap();
    let layout = Layout::of(app.screen());

    let card = "id:dashboard-wait-time";
    for card in [card, "id:dashboard-worth-a-look"] {
        let (edges, dashboard) = (layout.edges(card), layout.edges("id:dashboard"));
        assert!(
            edges.right <= dashboard.right,
            "{card} {edges:?} runs past {dashboard:?}"
        );
    }
    layout.assert_inside("id:dashboard-wait-stats", card);
    for figure in WAIT_FIGURES {
        layout.assert_inside(&format!("id:dashboard-wait-{figure}"), card);
        for part in ["value", "label"] {
            layout.assert_inside(&format!("id:dashboard-wait-{figure}-{part}"), card);
        }
    }
    layout.assert_truncated("id:dashboard-wait-total-label", EllipsizeMode::Tail);
}

// ---- Long text on the Add a project screen (BRUK-245) -------------------------------------------

/// The window's width in the narrow-window checks of Add a project.
const NARROW_WINDOW_WIDTH: f32 = 800.0;

/// A Bruk folder whose path is too long for one line beside Tracked projects in a window
/// [`NARROW_WINDOW_WIDTH`] wide, wherever the test's temporary folder is.
const LONG_BRUK_FOLDER: &str =
    "bruk-folder-of-the-payments-platform-team/kept-in-a-folder-with-a-rather-long-name";

/// Registers `names` in the database at `db_path`, each with a folder of its own in `temp`,
/// starts the app on it, and opens Add a project. The Bruk folder is the database's folder.
fn open_add_a_project(temp: &TempDir, db_path: std::path::PathBuf, names: &[&str]) -> App {
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    for name in names {
        let dir = temp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        db.register_project(name, &dir, "main", "").unwrap();
    }
    drop(db);
    let mut app = start_with_db(db_path);
    app.press("role:button[Register Project]").unwrap();
    app.wait_for("Add a project").unwrap();
    app
}

/// Add a project's header keeps the line under its title to one line beside Open Workspace at the
/// window's usual width, as before. In a window 800 points wide the line wraps instead, and Open
/// Workspace stays whole beside it, inside the window (BRUK-245).
#[test]
fn add_a_project_keeps_open_workspace_inside_a_narrow_window() {
    use nsh_core::prelude::{Size, px};

    let temp = TempDir::new().unwrap();
    let mut app = open_add_a_project(&temp, temp.path().join("factory.db"), &["ledger"]);
    let (header, subtitle, open) = (
        "id:register-header",
        "id:register-header-subtitle",
        "id:register-open-workspace",
    );
    let label = format!("{open} >> text:Open Workspace");

    // At the usual width the line and the Bruk folder keep to one line, uncut.
    {
        let layout = Layout::of(app.screen());
        layout.assert_one_line(subtitle);
        layout.assert_one_line(&label);
        layout.assert_inside(open, header);
        assert!(layout.edges(subtitle).right <= layout.edges(open).left);
        layout.assert_one_line("id:register-tracked-projects-folder");
        layout.assert_one_line("id:register-tracked-project-1-name");
    }

    app.set_viewport(Size::new(px(NARROW_WINDOW_WIDTH), px(920.0)))
        .unwrap();
    let layout = Layout::of(app.screen());
    layout.assert_wraps(subtitle);
    layout.assert_inside(subtitle, header);
    layout.assert_one_line(&label);
    layout.assert_inside(open, header);
    assert!(layout.edges(subtitle).right <= layout.edges(open).left);
    let edges = layout.edges(open);
    assert!(
        edges.right <= NARROW_WINDOW_WIDTH,
        "{open} {edges:?} runs past the window's edge"
    );
}

/// In a window 800 points wide, a tracked project's name too long for its row is cut with an
/// ellipsis before its badge, which stays whole, as do Open and Remove, and its path stays under
/// it, beside them. A long Bruk folder path wraps beside Tracked projects. All of it stays inside
/// the Tracked projects card, and a short name keeps to one line, uncut (BRUK-245).
#[test]
fn a_long_project_name_and_bruk_folder_stay_inside_tracked_projects() {
    use nsh_core::{
        EllipsizeMode,
        prelude::{Size, px},
    };

    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join(LONG_BRUK_FOLDER).join("factory.db");
    let mut app = open_add_a_project(&temp, db_path, &[LONG_PROJECT_NAME, "ledger"]);
    app.set_viewport(Size::new(px(NARROW_WINDOW_WIDTH), px(920.0)))
        .unwrap();
    let layout = Layout::of(app.screen());

    let card = "id:register-tracked-projects";
    let edges = layout.edges(card);
    assert!(
        edges.right <= NARROW_WINDOW_WIDTH,
        "{card} {edges:?} runs past the window's edge"
    );

    // The Bruk folder wraps beside the card's title, which stays whole.
    let (title, folder) = (
        format!("{card} >> text:Tracked projects"),
        "id:register-tracked-projects-folder",
    );
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|text| text.starts_with("Bruk folder: ") && text.ends_with(LONG_BRUK_FOLDER))
    );
    layout.assert_one_line(&title);
    layout.assert_wraps(folder);
    layout.assert_inside(folder, card);
    assert!(layout.edges(&title).right <= layout.edges(folder).left);

    // The long name is cut before its badge; the badge, Open and Remove stay whole.
    let row = "id:register-tracked-project-1";
    let (name, badge, path, actions) = (
        format!("{row}-name"),
        format!("{row}-badge"),
        format!("{row}-path"),
        format!("{row}-actions"),
    );
    assert!(
        app.screen()
            .matches(&format!("{row} >> text:{LONG_PROJECT_NAME}"))
            .unwrap()
    );
    layout.assert_inside(row, card);
    layout.assert_truncated(&name, EllipsizeMode::Tail);
    layout.assert_inside(&name, row);
    layout.assert_one_line(&format!("{badge} >> text:External clone"));
    layout.assert_inside(&badge, row);
    assert!(layout.edges(&name).right <= layout.edges(&badge).left);
    layout.assert_inside(&path, row);
    for label in ["Open", "Remove"] {
        layout.assert_one_line(&format!("{actions} >> text:{label}"));
    }
    layout.assert_inside(&actions, row);
    assert!(layout.edges(&badge).right <= layout.edges(&actions).left);
    assert!(layout.edges(&path).right <= layout.edges(&actions).left);

    // A short name keeps to one line, uncut.
    let row = "id:register-tracked-project-2";
    layout.assert_one_line(&format!("{row}-name"));
    layout.assert_inside(row, card);
}

#[test]
fn registration_tabs_have_one_stop_and_select_with_arrows() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));
    app.press("role:button[Register Project]").unwrap();
    app.wait_for("role:tablist[Registration method]").unwrap();
    let clone = "role:tab[Clone repository]";
    app.tab_to(clone);
    app.press_key("right").unwrap();
    app.wait_for("id:register-create-name").unwrap();
    assert!(app.screen().selected("id:register-mode-create").unwrap());
    app.press_key("tab").unwrap();
    app.press_key("shift+tab").unwrap();
    app.press_key("right").unwrap();
    assert!(app.screen().selected("id:register-mode-link").unwrap());
    app.press_key("home").unwrap();
    assert!(app.screen().selected(clone).unwrap());
}

#[test]
fn inbox_arrows_browse_filters_and_select_a_draft_without_sending() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.press_key("mod+i").unwrap();
    let all = "id:inbox-filter-all";
    let questions = "id:inbox-filter-questions";
    let request = "id:inbox-row-req-5a19";
    let pressed = |app: &App, id: &str| app.screen().accessibility_state(id).unwrap().pressed;
    app.tab_to(all);
    app.focus_to(
        "Inbox filters",
        "right",
        questions,
        factory_config::InboxFilter::ALL.len(),
    )
    .unwrap();
    assert_eq!(pressed(&app, all), Some(nsh_core::Checked::True));
    assert_eq!(pressed(&app, questions), Some(nsh_core::Checked::False));
    app.press_key("space").unwrap();
    assert_eq!(pressed(&app, questions), Some(nsh_core::Checked::True));
    assert_eq!(pressed(&app, all), Some(nsh_core::Checked::False));
    assert!(app.screen().selected(request).unwrap());
    assert!(
        app.screen()
            .shows("Which pricing page should the comparison table link to?")
    );
    let first = "role:radio[Link to /pricing]";
    app.tab_to(first);
    app.press_key("down").unwrap();
    assert!(
        app.screen()
            .selected("id:inbox-question-opt-enterprise")
            .unwrap()
    );
    app.press_key("up").unwrap();
    assert!(app.screen().selected(first).unwrap());
    app.wait_until_idle().unwrap();
    assert!(app.screen().selected(request).unwrap());
    assert!(app.screen().matches("id:inbox-send-answer").unwrap());
}

#[test]
fn main_title_bar_tracks_system_controls_in_and_out_of_full_screen() {
    use nsh_core::{EventKind, EventPayload, desktop::WindowEvent, geometry::Edges, prelude::px};
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    let toggle = "role:button[Toggle Sidebar]";
    let controls = "id:app-header-controls";
    let root = window_holding(&app, "id:app-header");
    for (left, right) in [(84.0, 0.0), (0.0, 0.0), (0.0, 140.0), (84.0, 0.0)] {
        app.engine().control().dispatch_event(
            root,
            EventKind::Window,
            EventPayload::Window(Box::new(WindowEvent::TitleBar(Edges {
                top: px(54.0),
                left: px(left),
                right: px(right),
                ..Default::default()
            }))),
        );
        app.settle();
        let layout = Layout::of(app.screen());
        let bar = layout.edges("id:app-header");
        assert_eq!(layout.edges(toggle).left, bar.left + left + 14.0);
        assert_eq!(layout.edges(controls).right, bar.right - right - 18.0);
    }
    // The workflow editor supplies the same window's other title bar.
    let editor_bar = watch_title_bar(&mut app, "wfe-header");
    app.press("id:sidebar-workflows-1").unwrap();
    app.press("id:wfo-inspector-edit").unwrap();
    app.wait_for("id:wfe-header-back").unwrap();
    editor_bar();
    app.tab_to("id:wfe-header-back");
    let main_bar = watch_title_bar(&mut app, "app-header");
    app.press_key("enter").unwrap();
    app.wait_for(toggle).unwrap();
    main_bar();
    app.tab_to(toggle);
    app.press_key("space").unwrap();
    assert!(!app.screen().matches("id:sidebar").unwrap());
}

#[test]
fn inbox_split_supports_drag_and_keyboard_limits_without_stealing_navigation() {
    use nsh_core::{geometry::point, prelude::px};
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.press_key("mod+i").unwrap();
    let width = |app: &App| Layout::of(app.screen()).edges("id:inbox-list").width();
    assert_eq!(width(&app), 326.0);
    assert_eq!(app.screen().count("role:splitter").unwrap(), 1);
    let handle = app.screen().id("role:splitter[Inbox list width]").unwrap();
    app.engine().control().dispatch_event(
        handle,
        nsh_core::EventKind::AccessibilityAction,
        nsh_core::EventPayload::Map(vec![(
            "actionName",
            nsh_core::PayloadValue::Str("increment".to_owned()),
        )]),
    );
    app.settle();
    assert_eq!(width(&app), 336.0);
    app.drag("role:splitter[Inbox list width]", point(px(20.0), px(0.0)))
        .unwrap();
    assert_eq!(width(&app), 356.0);
    assert!(
        app.screen()
            .matches("role:group[Inbox list width keyboard controls]")
            .unwrap()
    );
    // NSH mounts the handle after both panes. Only the grip is a Tab stop on macOS.
    app.tab_to("id:inbox-waiting-rules-btn");
    app.assert_focus_after("tab", "id:split-Inbox list width");
    app.press_key("left").unwrap();
    assert_eq!(width(&app), 346.0);
    app.press_key("right").unwrap();
    assert_eq!(width(&app), 356.0);
    app.press_keys(&["home", "left"]).unwrap();
    assert_eq!(width(&app), 226.0);
    app.press_keys(&["end", "right"]).unwrap();
    assert_eq!(
        Layout::of(app.screen())
            .edges("id:inbox-detail-pane")
            .width(),
        370.0
    );
    let detail = "id:inbox-detail-pane";
    let layout = Layout::of(app.screen());
    for action in [
        "id:inbox-allow-once",
        "id:inbox-allow-run",
        "id:inbox-always-allow-btn",
        "id:inbox-deny-btn",
    ] {
        layout.assert_within_sides(action, detail);
    }
    let final_width = width(&app);
    app.assert_focus_after("tab", "role:button[Toggle Sidebar]");
    app.press_key("left").unwrap();
    assert_eq!(width(&app), final_width);
}

#[test]
fn chat_split_and_work_queue_inspector_keep_their_sizes_while_open() {
    use nsh_core::prelude::{Size, px};
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    let width = |app: &App, id: &str| Layout::of(app.screen()).edges(id).width();
    app.press("id:sidebar-chats-1").unwrap();
    assert!(
        app.screen()
            .matches("role:splitter[Chat history width]")
            .unwrap()
    );
    app.tab_to("id:split-Chat history width");
    app.press_key("home").unwrap();
    assert_eq!(width(&app, "id:chat-history"), 196.0);
    app.press_key("end").unwrap();
    assert_eq!(width(&app, "id:chat-drop-zone"), 400.0);
    let layout = Layout::of(app.screen());
    for action in [
        "id:chat-attach-btn",
        "id:chat-composer-input",
        "id:chat-send-btn",
    ] {
        layout.assert_inside(action, "id:chat-drop-zone");
    }

    app.press("id:sidebar-work-queue-1").unwrap();
    let inspector = "id:wq-inspector-panel";
    assert_eq!(width(&app, inspector), 294.0);
    app.tab_to("id:split-Work Queue inspector divider");
    app.press_key("left").unwrap();
    assert_eq!(width(&app, inspector), 304.0);
    app.press_key("alt+mod+i").unwrap();
    assert!(
        !app.screen()
            .matches("role:splitter[Work Queue inspector divider]")
            .unwrap()
    );
    app.press_key("alt+mod+i").unwrap();
    assert_eq!(width(&app, inspector), 304.0);
    app.set_viewport(Size::new(px(960.0), px(740.0))).unwrap();
    assert!(width(&app, inspector) < 304.0);
    app.set_viewport(Size::new(px(1280.0), px(740.0))).unwrap();
    assert_eq!(width(&app, inspector), 304.0);
}

#[test]
fn inbox_requests_are_one_keyboard_stop_across_pending_and_answered_history() {
    use nsh_core::prelude::{Size, px};
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.set_viewport(Size::new(px(960.0), px(640.0))).unwrap();
    app.press_key("mod+i").unwrap();
    let tabs = "role:tablist[Inbox requests] >> role:tab";
    let current = "id:inbox-row-req-vitest";
    let review = "id:inbox-row-req-71d0";
    let toggle = "id:inbox-answered-toggle";
    assert_eq!(app.screen().count(tabs).unwrap(), 5);
    assert!(app.screen().selected(current).unwrap());
    app.tab_to(current);
    app.assert_focus_after("up", "id:inbox-row-req-5a19");
    assert!(app.screen().matches("id:inbox-send-answer").unwrap());
    app.assert_focus_after("up", review);
    assert!(app.screen().selected(review).unwrap());
    assert!(app.screen().matches("id:inbox-approve-review").unwrap());
    app.press_key("enter").unwrap();
    assert_eq!(app.screen().count(tabs).unwrap(), 5);
    app.assert_focus_after("tab", toggle);
    app.press_key("space").unwrap();
    assert_eq!(app.screen().count(tabs).unwrap(), 11);
    app.assert_focus_after("shift+tab", review);
    app.assert_focus_after("down", "id:inbox-row-req-5a19");
    app.assert_focus_after("down", current);
    app.assert_focus_after("down", "id:inbox-row-req-8f2c");
    app.assert_focus_after("down", "id:inbox-answered-row-ans-1");
    let last = "id:inbox-answered-row-ans-6";
    app.assert_focus_after("end", last);
    assert!(app.screen().selected(last).unwrap());
    Layout::of(app.screen()).assert_inside(last, "id:inbox-list");
    assert!(app.screen().shows("Approved & opened PR #339"));
    app.assert_focus_after("up", "id:inbox-answered-row-ans-5");
    app.assert_focus_after("home", "id:inbox-row-req-loop7");
    Layout::of(app.screen()).assert_inside("id:inbox-row-req-loop7", "id:inbox-list");
    app.press_key("end").unwrap();
    app.assert_focus_after("shift+tab", toggle);
    app.assert_focus_after("tab", last);
    app.assert_focus_after("tab", "id:inbox-open-run");
    app.assert_focus_after("shift+tab", last);

    // A pending filter refresh keeps an expanded history selection valid.
    app.press("id:inbox-filter-questions").unwrap();
    assert!(app.screen().selected(last).unwrap());
    app.shift_tab_to(toggle);
    app.press_key("space").unwrap();
    assert_eq!(app.screen().count(tabs).unwrap(), 1);
    assert!(app.screen().selected("id:inbox-row-req-5a19").unwrap());
    app.assert_focus_after("shift+tab", "id:inbox-row-req-5a19");
    app.press("id:inbox-filter-setup").unwrap();
    assert!(app.screen().shows("No matching requests"));
    assert_eq!(app.screen().count(tabs).unwrap(), 0);
    app.tab_to(toggle);
    app.press("id:inbox-filter-all").unwrap();
    assert_eq!(app.screen().count(tabs).unwrap(), 5);
    assert!(app.screen().selected("id:inbox-row-req-8f2c").unwrap());
}

#[test]
fn inbox_shortcuts_keep_the_next_request_reachable_after_answering() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.press_key("mod+i").unwrap();
    // The existing Inbox shortcuts also work before Tab enters the list.
    app.press_key("up").unwrap();
    assert!(app.screen().selected("id:inbox-row-req-5a19").unwrap());
    app.press_key("down").unwrap();
    let request = "id:inbox-row-req-vitest";
    assert!(app.screen().selected(request).unwrap());
    app.tab_to(request);
    app.assert_focus_after("tab", "id:inbox-answered-toggle");
    app.assert_focus_after("shift+tab", request);
    app.press_key("mod+enter").unwrap();
    app.wait_for("Answered today · 7").unwrap();
    assert!(!app.screen().matches(request).unwrap());
    assert!(app.screen().selected("id:inbox-row-req-8f2c").unwrap());
    app.assert_focus_after("up", "id:inbox-row-req-5a19");
    assert!(app.screen().shows("All 4"));

    // Answering the only request in the filter moves focus to history.
    app.press("id:inbox-filter-questions").unwrap();
    app.tab_to("id:inbox-row-req-5a19");
    app.assert_focus_after("mod+enter", "id:inbox-answered-toggle");
    app.wait_for("Answered today · 8").unwrap();
    assert!(app.screen().shows("No matching requests"));

    // A visible answer stays selected when it moves into expanded history.
    app.press_key("space").unwrap();
    app.press("id:inbox-filter-all").unwrap();
    app.tab_to("id:inbox-row-req-8f2c");
    app.press_key("mod+enter").unwrap();
    let moved = "id:inbox-answered-row-req-8f2c";
    assert!(app.screen().selected(moved).unwrap());
    app.assert_focus_after("shift+tab", "id:inbox-answered-toggle");
}

#[test]
fn color_themes_follow_the_accent_and_the_enabled_module_across_restarts() {
    use factory_module_api::{Module, ModuleManifest};
    use nsh_core::{platform::ColorScheme, prelude::AdaptiveColor};

    struct Studio;
    impl Module for Studio {
        fn manifest(&self) -> ModuleManifest {
            let package: serde_json::Value = serde_json::from_str(include_str!(
                "../../../../examples/native-module/themes/module.json"
            ))
            .unwrap();
            serde_json::from_value(package["manifest"].clone()).unwrap()
        }
    }
    let background = |app: &App, selector| {
        app.screen()
            .view_style(selector)
            .unwrap()
            .unwrap()
            .background_color
            .unwrap()
    };
    let _modules = use_modules(vec![std::sync::Arc::new(Studio)]);
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("settings.db");
    let mut app = start_with_db(path.clone());
    let selection = "id:sidebar-dashboard-btn";
    let select = "id:prefs-color-theme";
    let sidebar = "id:sidebar";
    let original = background(&app, sidebar);
    app.set_environment("yellow accent", |e| {
        e.accent_color = Some(AdaptiveColor::rgb(0xffcc00, 0xffd60a));
    })
    .unwrap();
    assert_eq!(background(&app, selection), 0xffcc00ff);
    assert_ne!(
        background(&app, "id:dashboard-empty-register-project"),
        0xffcc00ff
    );
    assert_eq!(background(&app, sidebar), original);
    app.wait_until_idle().unwrap();
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-appearance").unwrap();
    app.press(select).unwrap();
    app.wait_for("role:option[Paper · Studio]").unwrap();
    app.press("role:option[Paper · Studio]").unwrap();
    assert_eq!(background(&app, "id:prefs-surface"), 0xf7f3ecff);
    app.press_window_close("preferences").unwrap();
    assert_eq!(background(&app, selection), 0xffcc00ff);
    app.set_environment("blue accent", |e| {
        e.accent_color = Some(AdaptiveColor::rgb(0x007aff, 0x0a84ff));
    })
    .unwrap();
    assert_eq!(background(&app, selection), 0x007affff);
    assert_eq!(background(&app, sidebar), 0xeee8deff);
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-appearance").unwrap();
    app.press(select).unwrap();
    app.wait_for("role:option[Indigo · Studio]").unwrap();
    app.press("role:option[Indigo · Studio]").unwrap();
    assert_eq!(background(&app, "id:prefs-surface"), 0xf5f6ffff);
    app.press_window_close("preferences").unwrap();
    assert_eq!(background(&app, sidebar), 0xeceefaff);
    assert_eq!(background(&app, selection), 0x5147cbff);
    app.set_environment("dark mode", |e| e.color_scheme = ColorScheme::Dark)
        .unwrap();
    assert_eq!(background(&app, sidebar), 0x1d1f31ff);
    assert_eq!(background(&app, selection), 0xaca5ffff);
    drop(app);

    let mut app = start_with_db(path);
    app.wait_until_idle().unwrap();
    assert_eq!(background(&app, sidebar), 0xeceefaff);
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for("id:prefs-module-row-acme-themes").unwrap();
    app.press("id:prefs-module-row-acme-themes").unwrap();
    app.press("id:prefs-module-acme-themes-switch").unwrap();
    app.wait_for("id:prefs-module-acme-themes-off").unwrap();
    app.press("id:prefs-tab-appearance").unwrap();
    app.wait_for("macOS (saved theme unavailable)").unwrap();
    app.press_window_close("preferences").unwrap();
    assert_eq!(background(&app, sidebar), original);
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for("id:prefs-module-acme-themes-switch").unwrap();
    app.press("id:prefs-module-acme-themes-switch").unwrap();
    app.wait_for("Turned Studio on.").unwrap();
    app.press("id:prefs-tab-appearance").unwrap();
    app.wait_for("Indigo · Studio").unwrap();
    app.press(select).unwrap();
    app.press("role:option[macOS]").unwrap();
    app.press_window_close("preferences").unwrap();
    assert_eq!(background(&app, sidebar), original);
}
