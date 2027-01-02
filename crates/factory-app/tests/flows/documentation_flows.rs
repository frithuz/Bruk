//! The manual in a fresh Bruk, including before there is a Bruk folder.

use crate::common::*;
use factory_licenses::SbomFormat;
use nsh_core::file_dialog::FileRequest;
use tempfile::TempDir;

fn palette(app: &mut App, query: &str, command: &str) {
    app.press_key("mod+k").unwrap();
    app.wait_for("label:Search commands").unwrap();
    app.type_text("label:Search commands", query).unwrap();
    app.press(&format!("id:palette-{command}")).unwrap();
}

#[test]
fn command_search_keeps_focus_and_only_return_activates_the_highlight() {
    let tmp = TempDir::new().unwrap();
    let mut app = start_with_db(tmp.path().join("empty.db"));
    let field = "label:Search commands";
    // A shortcut after a click still sends the next key to the search field.
    app.press("id:sidebar-dashboard-btn").unwrap();
    app.press_key("mod+k").unwrap();
    app.wait_for(field).unwrap();
    app.press_key("n").unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some("n"));
    app.press("role:button[Close Command Palette]").unwrap();

    let toggle = "role:button[Toggle Sidebar]";
    app.assert_focus_after("tab", toggle);
    app.press_key("mod+k").unwrap();
    app.wait_for("role:dialog[Command Palette]").unwrap();
    app.wait_for("role:listbox[Commands]").unwrap();
    // Check the first step in the displayed order independently of where Inbox is.
    let commands = app
        .screen()
        .accessibility(Some("role:listbox[Commands]"))
        .unwrap()
        .unwrap();
    let mut options = commands
        .children
        .iter()
        .filter(|item| item.role == Some(nsh_core::AccessibilityRole::Option));
    let option = |app: &App, name: &str| app.screen().id(&format!("role:option[{name}]")).unwrap();
    for key in [None, Some("down")] {
        let next = options.next().expect("at least two commands");
        if let Some(key) = key {
            app.press_key(key).unwrap();
        }
        assert_eq!(
            app.screen().active_descendant(field).unwrap(),
            Some(option(&app, &next.name))
        );
    }
    app.highlight_to(field, "id:palette-inbox", 100).unwrap();
    assert_eq!(
        app.screen().active_descendant(field).unwrap(),
        Some(option(&app, "Go to Inbox"))
    );
    assert!(app.screen().selected("id:sidebar-dashboard-btn").unwrap());
    // A plain keystroke still goes to the input after navigating the list.
    app.press_key("n").unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some("n"));
    app.type_text(field, "o such command").unwrap();
    app.wait_for("text:/No commands match/").unwrap();
    assert_eq!(app.screen().active_descendant(field).unwrap(), None);
    app.press_key("enter").unwrap();
    assert!(app.screen().matches("id:command-palette").unwrap());
    app.press_key("escape").unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));
    app.press_key("escape").unwrap();
    assert!(!app.screen().matches("id:command-palette").unwrap());
    assert!(app.has_focus_ring(toggle));
    app.press_key("space").unwrap();
    assert!(!app.screen().matches("id:sidebar").unwrap());
}

#[test]
fn help_during_setup_opens_one_reader_and_leaves_setup_alone() {
    let tmp = TempDir::new().unwrap();
    let env = isolated_home_environment(tmp.path());
    let mut app = start_with_home_environment(env.clone());
    let help = ApplicationMenu::watch(&mut app, "Help");
    app.wait_for("Welcome to Bruk").unwrap();
    for _ in 0..2 {
        help.choose(&mut app, "Documentation");
        app.wait_for("id:docs-heading-using-bruk").unwrap();
        assert!(app.window_state("documentation").unwrap().unwrap().focused);
        assert_eq!(
            app.window_ids()
                .unwrap()
                .iter()
                .filter(|id| *id == "documentation")
                .count(),
            1
        );
        app.press_window_close("documentation").unwrap();
        assert!(app.window_state("documentation").unwrap().is_none());
        assert!(!app.quit());
    }
    assert!(app.shows("Welcome to Bruk"));
    assert!(!env.default_root.exists());
}

#[test]
fn palette_refocuses_the_reader_and_close_tracks_the_front_window() {
    let tmp = TempDir::new().unwrap();
    let mut app = start_with_db(tmp.path().join("empty.db"));
    let draggable = watch_title_bar(&mut app, "help-title-bar");
    palette(&mut app, "manual", "documentation");
    app.wait_for("id:docs-article").unwrap();
    draggable();
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-surface").unwrap();
    assert!(app.window_state("preferences").unwrap().unwrap().focused);
    app.press_key("mod+w").unwrap();
    assert!(app.window_state("preferences").unwrap().is_none());
    palette(&mut app, "licenses", "licenses");
    app.wait_for("id:licenses-row-fonts").unwrap();
    palette(&mut app, "help", "documentation");
    assert!(app.window_state("documentation").unwrap().unwrap().focused);
    app.press_key("mod+w").unwrap();
    assert!(app.window_state("documentation").unwrap().is_none());
    assert!(app.window_state("licenses").unwrap().is_some());
    app.press_window_close("licenses").unwrap();
    palette(&mut app, "docs", "documentation");
    app.wait_for("id:docs-article").unwrap();
    app.press_key("mod+w").unwrap();
    assert!(app.window_state("main").unwrap().unwrap().focused);
    assert!(!app.quit());
}

#[test]
fn licenses_are_one_stop_with_the_selected_notice_beside_them() {
    use nsh_core::prelude::{Size, px};

    let tmp = TempDir::new().unwrap();
    let mut app = start_with_db(tmp.path().join("licenses.db"));
    palette(&mut app, "licenses", "licenses");
    app.wait_for("role:tablist[Licenses]").unwrap();
    resize_window_holding(
        &mut app,
        "id:licenses-detail",
        Size::new(px(680.), px(480.)),
    );
    let fonts = "role:tab[Atkinson Hyperlegible]";
    let std = "role:tab[Standard library]";
    let notices = "id:license-notices";
    assert!(app.screen().selected(fonts).unwrap());
    app.tab_to(fonts);
    let before = Layout::of(app.screen()).edges(fonts);
    app.assert_focus_after("down", std);
    assert_eq!(Layout::of(app.screen()).edges(fonts), before);
    assert!(app.screen().selected(std).unwrap());
    app.wait_for(factory_licenses::STD_TITLE).unwrap();
    app.assert_focus_after("tab", notices);
    app.assert_focus_after("shift+tab", std);
    app.press_key("end").unwrap();
    let last = factory_licenses::embedded()
        .last()
        .map(|e| e.title)
        .or_else(|| factory_licenses::crate_licenses().last().map(|g| g.name))
        .unwrap_or("Standard library");
    let last = format!("role:tab[{last}]");
    assert!(app.screen().selected(&last).unwrap());
    Layout::of(app.screen()).assert_inside(&last, "id:licenses-scroll");
    app.press_key("home").unwrap();
    assert!(app.screen().selected(fonts).unwrap());
    Layout::of(app.screen()).assert_inside(fonts, "id:licenses-scroll");
    app.assert_focus_after("tab", notices);
    app.shift_tab_to(fonts);
    app.press_key("up").unwrap();
    assert!(app.screen().selected(&last).unwrap());
}

#[test]
fn licenses_downloads_the_embedded_sbom_and_keeps_the_selected_notice() {
    let tmp = TempDir::new().unwrap();
    let mut app = start_with_db(tmp.path().join("licenses.db"));
    palette(&mut app, "sbom", "licenses");
    let download = "role:button[Download SBOM]";
    let Ok(sbom) = factory_licenses::sbom() else {
        app.wait_for("id:licenses-sbom-missing").unwrap();
        assert!(!app.screen().matches(download).unwrap());
        assert!(!app.screen().matches("role:radio[SPDX JSON]").unwrap());
        return;
    };
    let std = "role:tab[Standard library]";
    app.press(std).unwrap();
    assert!(app.screen().selected("role:radio[CycloneDX JSON]").unwrap());
    app.tab_to(download);
    let path = tmp.path().join("bruk.cdx.json");
    app.on_save_dialog(None).unwrap();
    app.press_key("enter").unwrap();
    app.wait_until_idle().unwrap();
    assert!(!path.exists());
    assert!(app.screen().shows("CycloneDX JSON"));

    app.on_save_dialog(Some(tmp.path().join("missing/bruk.json")))
        .unwrap();
    app.press(download).unwrap();
    app.wait_for("text:/Couldn’t save the SBOM/").unwrap();
    for (format, label, filename) in [
        (SbomFormat::Spdx, "SPDX JSON", "bruk.spdx.json"),
        (SbomFormat::CycloneDx, "CycloneDX JSON", "bruk.cdx.json"),
    ] {
        app.press(&format!("role:radio[{label}]")).unwrap();
        app.wait_for(filename).unwrap();
        let path = tmp.path().join(filename);
        app.on_save_dialog(Some(path.clone())).unwrap();
        app.press(download).unwrap();
        app.wait_for(&format!("Saved the SBOM as {label}."))
            .unwrap();
        let FileRequest::SaveDialog(dialog) = app.screen().file_requests().last().unwrap() else {
            panic!("expected a save dialog");
        };
        assert_eq!(dialog.file_name.as_deref(), Some(filename));
        assert_eq!(std::fs::read(path).unwrap(), sbom.json(format).as_bytes());
        assert!(app.screen().selected(std).unwrap());
    }
}

fn selected_title(app: &App) -> Option<String> {
    let tree = app
        .screen()
        .accessibility(Some("role:tree[Contents]"))
        .unwrap()
        .unwrap();
    tree.children
        .into_iter()
        .find(|row| row.selected)
        .map(|row| row.name)
}

fn selected_topic(app: &App, id: &str) -> bool {
    selected_title(app).as_deref() == Some(factory_manual::page(id).unwrap().title.as_str())
}

fn reader(tmp: &TempDir) -> App {
    let mut app = start_with_db(tmp.path().join("manual.db"));
    palette(&mut app, "docs", "documentation");
    app.wait_for("id:docs-heading-using-bruk").unwrap();
    app
}

#[test]
fn contents_are_one_tab_stop_and_arrows_select_and_disclose_nested_pages() {
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    app.wait_for("role:tree[Contents]").unwrap();
    app.wait_for("role:toolbar[Documentation navigation]")
        .unwrap();
    app.press_key("mod+f").unwrap();
    app.press_key("tab").unwrap();
    assert!(selected_topic(&app, "index"));
    let page = factory_manual::page("projects").unwrap();
    app.move_to(
        "Contents",
        "down",
        page.title.as_str(),
        factory_manual::PAGES.len(),
        selected_title,
    )
    .unwrap();
    let projects = &format!("role:treeitem[{}]", page.title);
    assert!(app.screen().selected(projects).unwrap());
    assert_eq!(
        app.screen().accessibility_state(projects).unwrap().expanded,
        Some(false)
    );
    app.press_key("right").unwrap();
    assert_eq!(
        app.screen().accessibility_state(projects).unwrap().expanded,
        Some(true)
    );
    assert!(selected_topic(&app, &page.id));
    app.press_key("right").unwrap();
    let first = page.children().next().unwrap();
    assert!(selected_topic(&app, &first.id));
    Layout::of(app.screen())
        .assert_inside(&format!("id:docs-topic-{}", first.id), "id:docs-contents");
    app.press_key("left").unwrap();
    assert!(selected_topic(&app, &page.id));
    assert_eq!(
        app.screen().accessibility_state(projects).unwrap().expanded,
        Some(true)
    );
    app.press_key("left").unwrap();
    assert!(selected_topic(&app, "projects"));
    assert_eq!(
        app.screen().accessibility_state(projects).unwrap().expanded,
        Some(false)
    );
    app.press_key("shift+tab").unwrap();
    app.press_key("p").unwrap();
    assert_eq!(app.screen().input_text(SEARCH).unwrap(), Some("p"));
}

#[test]
fn contents_reach_every_page_once_and_indexes_open_separately() {
    use nsh_core::prelude::{Size, px};

    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    assert!(app.shows("Managing modules"));
    assert!(app.shows("Building on Bruk"));
    // Managing modules is promoted to the position of its link in the
    // everyday topics, even though the catalog lists it under the API guide.
    let index = factory_manual::page("index").unwrap();
    let managing = factory_manual::page("modules/managing").unwrap();
    let mut topics: Vec<_> = index.children().chain([managing]).collect();
    topics.sort_by_cached_key(|p| {
        index.links.iter().position(|link| {
            matches!(index.resolve(link), factory_manual::Link::Manual(target, _) if target.id == p.id)
        }).expect("top-level topic in the manual index")
    });
    let expected: Vec<_> = std::iter::once(index)
        .chain(topics)
        .map(|p| p.title.as_str())
        .collect();
    let tree = app
        .screen()
        .accessibility(Some("role:tree[Contents]"))
        .unwrap()
        .unwrap();
    let actual: Vec<_> = tree.children.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(actual, expected);
    app.press("id:docs-topic-modules").unwrap();
    app.wait_for("id:docs-heading-writing-a-module").unwrap();
    assert!(
        !app.screen()
            .matches("id:docs-topic-modules/agent-providers")
            .unwrap()
    );
    // The contents tree virtualizes offscreen rows. Give the fully expanded
    // catalog room to mount every topic before counting layout nodes.
    resize_window_holding(
        &mut app,
        "id:docs-article",
        Size::new(
            px(960.),
            px(200. + 40. * factory_manual::PAGES.len() as f32),
        ),
    );
    for p in factory_manual::PAGES.iter() {
        if p.parent.is_some() && p.children().next().is_some() {
            app.press(&format!("id:docs-toggle-{}", p.id)).unwrap();
        }
    }
    let nodes = app.screen().layout_nodes();
    let mut actual: Vec<_> = nodes
        .iter()
        .filter_map(|n| n.test_id.as_deref()?.strip_prefix("docs-topic-"))
        .collect();
    let mut expected: Vec<_> = factory_manual::PAGES
        .iter()
        .map(|p| p.id.as_str())
        .collect();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
    app.press("id:docs-topic-modules/agent-providers/sessions")
        .unwrap();
    app.wait_for("id:docs-heading-agent-sessions").unwrap();
    assert!(selected_topic(&app, "modules/agent-providers/sessions"));
    if let Some(page) = factory_manual::PAGES.iter().find(|p| p.headings.len() == 1) {
        app.press(&format!("id:docs-topic-{}", page.id)).unwrap();
        assert!(!app.screen().matches("id:docs-outline").unwrap());
    }
}

#[test]
fn outline_jumps_and_the_sidebar_fits_at_minimum_size() {
    use nsh_core::prelude::{Size, px};
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    resize_window_holding(&mut app, "id:docs-article", Size::new(px(760.), px(480.)));
    app.press("id:docs-toggle-workflows").unwrap();
    app.press("id:docs-topic-workflows/statecharts").unwrap();
    app.press("id:docs-outline").unwrap();
    app.wait_for("role:option[Approval and waiting cycles]")
        .unwrap();
    // The outline skips the page title. New sections can move the target down the list.
    let page = factory_manual::page("workflows/statecharts").unwrap();
    let index = page.headings[1..]
        .iter()
        .position(|heading| heading.id == "approval-and-waiting-cycles")
        .expect("approval section in the workflow outline");
    app.press_key("home").unwrap();
    for _ in 0..index {
        app.press_key("down").unwrap();
    }
    app.press_key("enter").unwrap();
    app.settle();
    check_reference(
        &mut app,
        "bruk://manual/workflows/statecharts#approval-and-waiting-cycles",
    );
    let layout = Layout::of(app.screen());
    let article = layout.edges("id:docs-article");
    assert!(article.right <= 760.);
    layout.assert_within_sides("id:docs-outline", "id:docs-article");
}

fn heading_top(app: &App, id: &str) -> f32 {
    Layout::of(app.screen())
        .edges(&format!("id:docs-heading-{id}"))
        .top
}

#[test]
fn links_and_history_restore_the_reading_position() {
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    assert!(!app.screen().enabled("id:docs-back").unwrap());
    app.press("id:docs-article >> text:Authoring a workflow")
        .unwrap();
    app.wait_for("id:docs-heading-failure-and-bounded-retries")
        .unwrap();
    assert!(selected_topic(&app, "workflows/statecharts"));
    app.press("id:docs-outline").unwrap();
    app.press("role:option[Failure and bounded retries]")
        .unwrap();
    app.scroll("id:docs-article", nsh_core::prelude::px(96.))
        .unwrap();
    let saved = heading_top(&app, "failure-and-bounded-retries");
    app.press("id:docs-article >> text:Retry Step").unwrap();
    app.wait_for("id:docs-heading-retry-step-on-a-failed-run")
        .unwrap();
    let retry = heading_top(&app, "retry-step-on-a-failed-run");
    assert!((80.0..720.0).contains(&retry), "{retry}");
    app.press("id:docs-back").unwrap();
    assert_eq!(heading_top(&app, "failure-and-bounded-retries"), saved);
    app.press("id:docs-forward").unwrap();
    assert_eq!(heading_top(&app, "retry-step-on-a-failed-run"), retry);
    app.press("id:docs-back").unwrap();
    app.press("id:docs-back").unwrap();
    assert!(heading_top(&app, "authoring-a-workflow") > 0.);
    app.press("id:docs-topic-projects").unwrap();
    assert!(!app.screen().enabled("id:docs-forward").unwrap());
}

#[test]
fn outside_links_stay_here_and_nested_links_resolve_from_their_page() {
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    app.press("id:docs-topic-agents").unwrap();
    app.press("id:docs-article >> text:Agent Client Protocol")
        .unwrap();
    app.wait_for("This link goes outside the offline manual.")
        .unwrap();
    app.press("id:docs-dismiss").unwrap();
    app.press("id:docs-back").unwrap();
    assert!(selected_topic(&app, "index"));
    app.press("id:docs-toggle-modules").unwrap();
    app.press("id:docs-toggle-modules/agent-providers").unwrap();
    app.press("id:docs-topic-modules/agent-providers/settings")
        .unwrap();
    app.press("id:docs-article >> text:Picking one of Bruk's secrets")
        .unwrap();
    app.wait_for("id:docs-heading-picking-one-of-bruks-secrets")
        .unwrap();
    assert!(selected_topic(&app, "modules/settings-panes"));
}

#[test]
fn run_guide_opens_from_both_indexes_and_the_original_section() {
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    let guide = "workflows/following-a-run";
    app.press("id:docs-article >> text:Following a run")
        .unwrap();
    app.wait_for("id:docs-heading-keyboard-shortcuts").unwrap();
    assert!(selected_topic(&app, guide));
    app.press("id:docs-article >> text:phrases and part names")
        .unwrap();
    app.wait_for("id:docs-heading-words-for-a-run").unwrap();
    assert!(selected_topic(&app, "workflows/statecharts"));
    app.press("id:docs-topic-workflows").unwrap();
    app.press("id:docs-outline").unwrap();
    app.press("role:option[A run's view]").unwrap();
    app.settle();
    check_reference(&mut app, "bruk://manual/workflows#a-runs-view");
    app.press("id:docs-article >> text:manage stored output")
        .unwrap();
    app.wait_for("id:docs-heading-storage-pauses-and-cleanup")
        .unwrap();
    assert!(selected_topic(&app, guide));
    check_reference(
        &mut app,
        "bruk://manual/workflows/following-a-run#storage-pauses-and-cleanup",
    );
}

#[test]
fn same_page_visits_restore_offsets_without_recording_scrolls() {
    use nsh_core::prelude::px;
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    app.press("id:docs-topic-workflows").unwrap();
    app.press("id:docs-article >> text:A project's runs")
        .unwrap();
    app.scroll("id:docs-article", px(68.)).unwrap();
    let first = heading_top(&app, "a-projects-runs");
    app.press("id:docs-outline").unwrap();
    app.press("role:option[Parallel blocks]").unwrap();
    app.scroll("id:docs-article", px(42.)).unwrap();
    let second = heading_top(&app, "parallel-blocks");
    assert!(heading_top(&app, "a-projects-runs") < first);
    app.press("id:docs-back").unwrap();
    assert_eq!(heading_top(&app, "a-projects-runs"), first);
    app.press("id:docs-forward").unwrap();
    assert_eq!(heading_top(&app, "parallel-blocks"), second);
    app.press_window_close("documentation").unwrap();
    palette(&mut app, "docs", "documentation");
    assert_eq!(heading_top(&app, "parallel-blocks"), second);
}

const SEARCH: &str = "label:Search the manual";
fn query(app: &mut App, q: &str) {
    app.clear(SEARCH).unwrap();
    app.type_text(SEARCH, q).unwrap();
}

fn check_results(app: &mut App, q: &str, limit: usize) {
    assert_eq!(app.screen().input_text(SEARCH).unwrap(), Some(q));
    let expected = factory_manual::search(q, limit + 1);
    let mut selectors = expected
        .iter()
        .take(limit)
        .map(|hit| format!("id:docs-hit-{}#{}", hit.page.id, hit.heading.id))
        .collect::<Vec<_>>();
    if expected.len() > limit {
        selectors.push("id:docs-more".to_owned());
    }
    // A command list virtualizes its cells. Walk the results in keyboard
    // order from the current highlight and check the excerpt of each.
    app.press_key("mod+f").unwrap();
    let current = app.screen().active_descendant(SEARCH).unwrap().unwrap();
    let start = selectors
        .iter()
        .position(|s| app.screen().press_target(s).unwrap() == Some(current))
        .unwrap();
    for step in 0..selectors.len() {
        let i = (start + step) % selectors.len();
        let target = app.screen().press_target(&selectors[i]).unwrap().unwrap();
        assert_eq!(
            app.screen().active_descendant(SEARCH).unwrap(),
            Some(target),
            "{}",
            selectors[i]
        );
        if i < limit {
            assert!(
                app.screen().texts().contains(&expected[i].excerpt.as_str()),
                "{}",
                expected[i].excerpt
            );
        }
        app.press_key("down").unwrap();
    }
    assert_eq!(
        app.screen().active_descendant(SEARCH).unwrap(),
        app.screen().press_target(&selectors[start]).unwrap()
    );
}

#[test]
fn search_keeps_the_shared_order_and_query_across_visits() {
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    app.press_key("mod+f").unwrap();
    app.press_key("i").unwrap();
    assert_eq!(app.screen().input_text(SEARCH).unwrap(), Some("i"));
    for q in [
        "intake settings",
        "onDone",
        "ONDONE",
        "How do I retry a failed check?",
    ] {
        query(&mut app, q);
        check_results(&mut app, q, 8);
    }
    let q = "How do I retry a failed check?";
    let start = app.screen().active_descendant(SEARCH).unwrap();
    app.press_key("down").unwrap();
    assert_ne!(app.screen().active_descendant(SEARCH).unwrap(), start);
    app.press_key("up").unwrap();
    assert_eq!(app.screen().active_descendant(SEARCH).unwrap(), start);

    let retry = "workflows#retry-step-on-a-failed-run";
    app.highlight_to(SEARCH, &format!("id:docs-hit-{retry}"), 8)
        .unwrap();
    assert!(!app.screen().enabled("id:docs-back").unwrap());
    app.press_key("enter").unwrap();
    check_destination(&mut app, &format!("bruk://manual/{retry}"));
    check_results(&mut app, q, 8);

    let failure = "workflows/statecharts#failure-and-bounded-retries";
    let row = format!("id:docs-hit-{failure}");
    app.highlight_to(SEARCH, &row, 8).unwrap();
    app.press(&row).unwrap();
    check_destination(&mut app, &format!("bruk://manual/{failure}"));
    check_results(&mut app, q, 8);
    app.press_key("escape").unwrap();
    assert!(selected_topic(&app, "workflows/statecharts"));
}

#[test]
fn misses_and_more_results_leave_the_article_alone() {
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    query(&mut app, "workflow");
    for _ in 1..8 {
        app.press_key("down").unwrap();
    }
    let hit = factory_manual::search("workflow", 8).pop().unwrap();
    let last = format!("id:docs-hit-{}#{}", hit.page.id, hit.heading.id);
    let selected = format!("role:option[{} — {}]", hit.page.title, hit.heading.text);
    assert_eq!(
        app.screen().active_descendant(SEARCH).unwrap(),
        Some(app.screen().id(&selected).unwrap())
    );
    Layout::of(app.screen()).assert_inside(&last, "id:docs-results");
    app.press("id:docs-more").unwrap();
    let next = factory_manual::search("workflow", 9).pop().unwrap();
    let next = format!("id:docs-hit-{}#{}", next.page.id, next.heading.id);
    assert_eq!(
        app.screen().active_descendant(SEARCH).unwrap(),
        app.screen().press_target(&next).unwrap()
    );
    Layout::of(app.screen()).assert_inside(&next, "id:docs-results");
    check_results(&mut app, "workflow", 16);
    query(&mut app, "nohitsforthisterm");
    app.wait_for("text:/No matches/").unwrap();
    assert!(!app.screen().enabled("id:docs-back").unwrap());
    app.press("id:docs-clear").unwrap();
    assert!(selected_topic(&app, "index"));
}

fn paste_reference(app: &mut App, uri: &str) {
    app.press_key("mod+f").unwrap();
    app.clear(SEARCH).unwrap();
    app.paste(SEARCH, &nsh_core::PasteEvent::new(uri)).unwrap();
    app.press_key("enter").unwrap();
}

fn check_destination(app: &mut App, uri: &str) -> &'static factory_manual::Page {
    app.press("id:docs-copy").unwrap();
    assert_eq!(app.screen().clipboard(), Some(uri));
    let Some(factory_manual::Link::Manual(page, heading)) = factory_manual::citation(uri) else {
        panic!("invalid reference {uri}");
    };
    if let Some(h) = heading {
        let article = Layout::of(app.screen()).edges("id:docs-article");
        let top = heading_top(app, &h.id);
        assert!(
            (article.top..article.bottom).contains(&top),
            "{uri} at {top}"
        );
    }
    page
}

fn check_reference(app: &mut App, uri: &str) {
    let page = check_destination(app, uri);
    assert!(selected_topic(app, &page.id));
    Layout::of(app.screen())
        .assert_inside(&format!("id:docs-topic-{}", page.id), "id:docs-contents");
}

#[cfg(unix)]
#[cfg(unix)]
#[test]
fn installed_guides_share_search_references_and_history_with_the_manual() {
    use serde_json::json;
    use std::{fs, os::unix::fs::PermissionsExt};

    let tmp = TempDir::new().unwrap();
    let package = tmp.path().join("modules/external/acme.notes");
    fs::create_dir_all(&package).unwrap();
    let run = package.join("run");
    fs::write(&run, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        package.join("module.json"),
        json!({
            "entrypoint":"run",
            "protocol":{"major":1, "minor":0},
            "features":[], "required_features":[],
            "manifest":{
                "id":"acme.notes","name":"Field Notes","version":"1.0.0",
                "api_version":factory_module_api::API_VERSION, "capabilities":[],
                "contributions":{"manual":{"pages":[
                    {"id":"start","path":"start.md"},
                    {"id":"setup","path":"setup.md"}
                ]}}
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        package.join("start.md"),
        "# First steps\n\n[Configure](setup.md#token)\n",
    )
    .unwrap();
    fs::write(package.join("setup.md"), "# Configure notes\n\n## Token\n\nEnter a quillstone key.\n\n[Manual](bruk://manual/index)\n").unwrap();

    let mut app = start_with_db(tmp.path().join("manual.db"));
    wait_for_event(&mut app, |event| {
        matches!(event, AppEvent::ModuleHostStarted)
    });
    // Isolated profiles skip the automatic scan on launch.
    const ROW: &str = "id:prefs-module-row-acme-notes";
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-module-rescan").unwrap();
    app.wait_for(ROW).unwrap();
    app.press_window_close("preferences").unwrap();
    palette(&mut app, "docs", "documentation");
    app.wait_for("id:docs-heading-using-bruk").unwrap();
    let uri = "bruk://module-manual/acme.notes/setup#token";
    app.press("id:docs-topic-module:acme.notes/start").unwrap();
    app.wait_for("id:docs-heading-first-steps").unwrap();
    assert!(app.shows("From the Field Notes module"));
    app.press("id:docs-article >> text:Configure").unwrap();
    app.wait_for("id:docs-heading-token").unwrap();
    app.press("id:docs-copy").unwrap();
    assert_eq!(app.screen().clipboard(), Some(uri));
    app.press("id:docs-article >> text:Manual").unwrap();
    app.wait_for("id:docs-heading-using-bruk").unwrap();
    app.press("id:docs-back").unwrap();
    app.wait_for("id:docs-heading-token").unwrap();
    app.press("id:docs-forward").unwrap();
    app.wait_for("id:docs-heading-using-bruk").unwrap();
    query(&mut app, "quillstone");
    app.wait_for("id:docs-hit-module:acme.notes/setup#token")
        .unwrap();
    assert!(app.shows("Configure notes · Field Notes"));
    app.press_key("enter").unwrap();
    app.wait_for("id:docs-heading-token").unwrap();
    app.press("id:docs-clear").unwrap();
    paste_reference(&mut app, uri);
    app.press("id:docs-copy").unwrap();
    assert_eq!(app.screen().clipboard(), Some(uri));

    // Reopening a window keeps its history. A rescan must invalidate the
    // article as well as old search results.
    app.press_window_close("documentation").unwrap();
    fs::remove_dir_all(package).unwrap();
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-module-rescan").unwrap();
    app.wait_for_gone(ROW, std::time::Duration::from_secs(5))
        .unwrap();
    app.press_window_close("preferences").unwrap();
    palette(&mut app, "docs", "documentation");
    app.wait_for("id:docs-unavailable").unwrap();
    app.press("id:docs-return").unwrap();
    app.wait_for("id:docs-heading-using-bruk").unwrap();
    app.press("id:docs-back").unwrap();
    app.wait_for("id:docs-unavailable").unwrap();
    query(&mut app, "quillstone");
    app.wait_for("text:/No matches/").unwrap();
}

#[test]
fn references_round_trip_with_shared_page_and_heading_ids() {
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    check_reference(&mut app, "bruk://manual/index");
    for uri in [
        "bruk://manual/modules/host-guarantees",
        "bruk://manual/modules/agent-providers/sessions",
        "bruk://manual/index",
        "bruk://manual/workflows/statecharts#approval-and-waiting-cycles",
        "bruk://manual/workflows/statecharts#failure-and-bounded-retries",
    ] {
        paste_reference(&mut app, uri);
        check_reference(&mut app, uri);
    }
    app.press("id:docs-back").unwrap();
    check_reference(
        &mut app,
        "bruk://manual/workflows/statecharts#approval-and-waiting-cycles",
    );
    app.press("id:docs-forward").unwrap();
    check_reference(
        &mut app,
        "bruk://manual/workflows/statecharts#failure-and-bounded-retries",
    );
    let page = factory_manual::page("workflows/statecharts").unwrap();
    let yaml = page
        .fences
        .iter()
        .map(|(_, r)| &page.markdown[r.clone()])
        .find(|s| s.contains("id: retry-check"))
        .unwrap();
    app.press("id:docs-heading-failure-and-bounded-retries >> label:Copy code")
        .unwrap();
    assert_eq!(app.screen().clipboard(), Some(yaml));
}

#[test]
fn invalid_references_preserve_both_the_article_and_forward_history() {
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    app.press("id:docs-topic-agents").unwrap();
    app.press("id:docs-back").unwrap();
    for bad in [
        "bruk://manual/missing",
        "bruk://manual/index#bad",
        "bruk://manual/../docs",
        "file:///etc/hosts",
        "https://example.com",
        "mailto:help@example.com",
        "../man/README.md",
    ] {
        paste_reference(&mut app, bad);
        app.wait_for("text:/reference is unavailable/").unwrap();
        assert!(!app.screen().enabled("id:docs-back").unwrap());
        assert!(app.screen().enabled("id:docs-forward").unwrap());
        assert!(app.screen().matches("id:docs-heading-using-bruk").unwrap());
    }
    app.press_key("escape").unwrap();
    app.press("id:docs-forward").unwrap();
    check_reference(&mut app, "bruk://manual/agents");
}

#[test]
fn help_shortcuts_reuse_the_reader_and_preserve_search_and_history() {
    for (title, reference) in [
        ("Workflow Reference", "bruk://manual/workflows/statecharts"),
        ("Module API", "bruk://manual/modules#writing-a-module"),
    ] {
        let tmp = TempDir::new().unwrap();
        let mut app = start_with_home_environment(isolated_home_environment(tmp.path()));
        let help = ApplicationMenu::watch(&mut app, "Help");
        app.wait_for("Welcome to Bruk").unwrap();
        help.choose(&mut app, title);
        app.wait_for("id:docs-article").unwrap();
        check_reference(&mut app, reference);
        app.press("id:docs-back").unwrap();
        app.press("id:docs-article >> text:Reading and searching the manual")
            .unwrap();
        app.wait_for("id:docs-heading-sharing-a-reference").unwrap();
        check_reference(&mut app, "bruk://manual/about/documentation");
        query(&mut app, "intake settings");
        help.choose(&mut app, title);
        assert!(app.window_state("documentation").unwrap().unwrap().focused);
        check_results(&mut app, "intake settings", 8);
        app.press("id:docs-clear").unwrap();
        check_reference(&mut app, reference);
        app.press("id:docs-back").unwrap();
        check_reference(&mut app, "bruk://manual/about/documentation");
    }
}

/// Also run against the temporary manual in scripts/check-manual-rebuild.bats.
/// Compare against the source independently so a stale build of the catalog
/// cannot agree with a stale reader.
#[test]
fn installed_manual_opens_each_public_page_and_every_repeated_heading() {
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    for p in factory_manual::PAGES.iter() {
        assert_eq!(
            std::fs::read_to_string(format!("../../man/{}", p.source)).unwrap(),
            p.markdown
        );
        paste_reference(&mut app, &p.uri);
        assert!(selected_topic(&app, &p.id));
        let nodes = app.screen().layout_nodes();
        let groups = nodes
            .iter()
            .filter_map(|n| n.test_id.as_deref()?.strip_prefix("docs-heading-"))
            .collect::<Vec<_>>();
        assert_eq!(
            groups,
            p.headings.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
            "{}",
            p.id
        );
        let mut titles = std::collections::HashSet::new();
        for h in &p.headings {
            if !titles.insert(&h.text) {
                let uri = p.reference(Some(&h.id)).unwrap();
                paste_reference(&mut app, &uri);
                check_reference(&mut app, &uri);
            }
        }
    }
}

#[test]
fn narrow_pages_wrap_prose_and_scroll_tables_and_code_independently() {
    use nsh_core::prelude::{Size, px};
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    resize_window_holding(&mut app, "id:docs-article", Size::new(px(760.), px(480.)));
    let horizontal = |app: &App, text: &str| {
        let nodes = app.screen().layout_nodes();
        let mut node = nodes
            .iter()
            .find(|n| n.text.as_ref().is_some_and(|t| t.text.text.contains(text)))
            .unwrap();
        let inner = format!("view:{}", node.id);
        while !node.scroll.as_ref().is_some_and(|s| s.horizontal) {
            node = nodes
                .iter()
                .find(|n| n.id == node.parent)
                .expect("a horizontal scroller around the text");
        }
        let layout = Layout::of(app.screen());
        let scroller = format!("view:{}", node.id);
        layout.assert_within_sides(&scroller, "id:docs-article");
        layout.assert_scrolls_sideways_to(&scroller, &inner);
    };
    horizontal(&app, "What's in it");
    paste_reference(
        &mut app,
        "bruk://manual/workflows/statecharts#failure-and-bounded-retries",
    );
    horizontal(&app, "id: retry-check");
    Layout::of(app.screen())
        .assert_wraps("id:docs-article >> text:/This command deliberately exits/");
    app.scroll("id:docs-article", px(150.)).unwrap();
    resize_window_holding(&mut app, "id:docs-article", Size::new(px(780.), px(520.)));
    assert!(
        heading_top(&app, "failure-and-bounded-retries")
            < Layout::of(app.screen()).edges("id:docs-article").top
    );
}

#[test]
fn run_guide_shortcuts_and_old_palette_terms_open_the_same_views() {
    let tmp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(tmp.path().join("factory.db"));
    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    app.wait_for("id:rp-story-scroll").unwrap();
    for (key, command, query, target) in [
        ("mod+2", "run-route-map", "route map", "id:rp-route-scroll"),
        ("mod+3", "run-timeline", "timeline", "id:rp-timeline-scroll"),
        ("mod+4", "run-activity", "output", "id:rp-log-heading"),
        ("mod+5", "run-changes", "diff", "id:rp-change-scroll"),
    ] {
        palette(&mut app, query, command);
        app.wait_for(target).unwrap();
        app.press_key("mod+1").unwrap();
        app.wait_for("id:rp-story-scroll").unwrap();
        app.press_key(key).unwrap();
        app.wait_for(target).unwrap();
        palette(&mut app, "story", "run-story");
        app.wait_for("id:rp-story-scroll").unwrap();
    }
    app.press_key("mod+k").unwrap();
    app.type_text("label:Search commands", "find in activity")
        .unwrap();
    assert!(!app.screen().matches("id:palette-run-find").unwrap());
    // Escape clears a nonempty search first.
    app.press_keys(&["escape", "escape"]).unwrap();
    assert!(!app.screen().matches("id:command-palette").unwrap());
    app.press_key("mod+4").unwrap();
    palette(&mut app, "find in activity", "run-find");
    app.wait_for("id:rp-find").unwrap();
    app.press_key("z").unwrap();
    assert_eq!(app.screen().input_text("id:rp-find").unwrap(), Some("z"));
}

#[test]
fn find_in_the_view_menu_belongs_to_the_front_activity_window() {
    let tmp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(tmp.path().join("factory.db"));
    let view = ApplicationMenu::watch(&mut app, "View");
    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    app.wait_for("id:rp-story-scroll").unwrap();
    let find = "Find in Activity…";
    assert!(!view.enabled(find));
    view.choose(&mut app, "Activity");
    app.wait_for("id:rp-log-heading").unwrap();
    assert!(view.enabled(find));
    if app.screen().matches("id:rp-find").unwrap() {
        app.press("id:rp-filter-toggle").unwrap();
    }
    assert!(!app.screen().matches("id:rp-find").unwrap());

    // A separate reader window has its own Find shortcut. Leaving
    // Activity open behind it must not redirect the keystroke.
    palette(&mut app, "documentation", "documentation");
    app.wait_for("id:docs-article").unwrap();
    assert!(!view.enabled(find));
    app.press_key("mod+f").unwrap();
    app.press_key("i").unwrap();
    assert_eq!(app.screen().input_text(SEARCH).unwrap(), Some("i"));
    app.press_window_close("documentation").unwrap();
    app.wait_for("id:rp-log-heading").unwrap();
    assert!(!app.screen().matches("id:rp-find").unwrap());

    view.choose(&mut app, find);
    app.wait_for("id:rp-find").unwrap();
    app.press_key("a").unwrap();
    assert_eq!(app.screen().input_text("id:rp-find").unwrap(), Some("a"));
}
