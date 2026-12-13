//! The manual in a fresh Bruk, including before there is a Bruk folder.
mod common;

use common::*;
use nsh_core::{
    Command, EventKind, EventPayload, MountItem, PayloadValue, ROOT_ID,
    desktop::{DesktopCommand, MenuItem},
};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

// Headless exposes menu shortcuts and context menus. For an unbound
// application menu item, act on the very menu sent to the platform.
#[derive(Default, Clone)]
struct Help(Arc<Mutex<Vec<MenuItem>>>);

impl Help {
    fn watch(app: &mut App) -> Self {
        let help = Self::default();
        let menus = help.clone();
        app.observe(move |_, batch| {
            for item in &batch.items {
                if let MountItem::Command {
                    command: Command::Desktop(command),
                    ..
                } = item
                    && let DesktopCommand::SetMenu(Some(bar)) = &**command
                {
                    for menu in bar.iter() {
                        if let MenuItem::Submenu { label, items, .. } = menu
                            && label == "Help"
                        {
                            menus.0.lock().unwrap().clone_from(items);
                        }
                    }
                }
            }
        });
        help
    }

    fn choose(&self, app: &mut App, title: &str) {
        app.wait_until_idle().unwrap();
        let id = self
            .0
            .lock()
            .unwrap()
            .iter()
            .find_map(|item| match item {
                MenuItem::Action(a) if a.label == title && a.enabled => Some(a.id),
                _ => None,
            })
            .expect(title);
        assert_ne!(id, 0);
        app.engine().control().dispatch_event(
            ROOT_ID,
            EventKind::Menu,
            EventPayload::Map(vec![("id", PayloadValue::Number(id.into()))]),
        );
        app.settle();
    }
}

fn palette(app: &mut App, query: &str, command: &str) {
    app.press_key("mod+k").unwrap();
    app.wait_for("id:command-palette-input").unwrap();
    app.type_text("id:command-palette-input", query).unwrap();
    app.press(&format!("id:palette-{command}")).unwrap();
}

#[test]
fn help_during_setup_opens_one_reader_and_leaves_setup_alone() {
    let tmp = TempDir::new().unwrap();
    let env = isolated_home_environment(tmp.path());
    let mut app = start_with_home_environment(env.clone());
    let help = Help::watch(&mut app);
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
    palette(&mut app, "manual", "documentation");
    app.wait_for("id:docs-article").unwrap();
    app.press_key("mod+,").unwrap();
    app.wait_for("No agents yet").unwrap();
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

fn reader(tmp: &TempDir) -> App {
    let mut app = start_with_db(tmp.path().join("manual.db"));
    palette(&mut app, "docs", "documentation");
    app.wait_for("id:docs-heading-using-bruk").unwrap();
    app
}

#[test]
fn contents_reach_every_page_once_and_indexes_open_separately() {
    let tmp = TempDir::new().unwrap();
    let mut app = reader(&tmp);
    assert!(app.shows("Managing modules"));
    assert!(app.shows("Building on Bruk"));
    app.press("id:docs-topic-modules").unwrap();
    app.wait_for("id:docs-heading-writing-a-module").unwrap();
    assert!(
        !app.screen()
            .matches("id:docs-topic-modules/agent-providers")
            .unwrap()
    );
    for p in factory_manual::PAGES {
        if p.parent.is_some() && p.children().next().is_some() {
            app.press(&format!("id:docs-toggle-{}", p.id)).unwrap();
        }
    }
    let nodes = app.screen().layout_nodes();
    let mut actual: Vec<_> = nodes
        .iter()
        .filter_map(|n| n.test_id.as_deref()?.strip_prefix("docs-topic-"))
        .collect();
    let mut expected: Vec<_> = factory_manual::PAGES.iter().map(|p| p.id).collect();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
    app.press("id:docs-topic-modules/agent-providers/sessions")
        .unwrap();
    app.wait_for("id:docs-heading-agent-sessions").unwrap();
    assert!(
        app.screen()
            .selected("id:docs-topic-modules/agent-providers/sessions")
            .unwrap()
    );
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
    app.wait_for("Approval and waiting cycles").unwrap();
    app.press_key("down").unwrap();
    app.press_key("down").unwrap();
    app.press_key("enter").unwrap();
    app.settle();
    let layout = Layout::of(app.screen());
    let top = layout
        .edges("id:docs-heading-approval-and-waiting-cycles")
        .top;
    let article = layout.edges("id:docs-article");
    assert!(
        (article.top..article.bottom).contains(&top),
        "{top} {article:?}"
    );
    assert!(article.right <= 760.);
    layout.assert_within_sides("id:docs-outline", "id:docs-article");
}
