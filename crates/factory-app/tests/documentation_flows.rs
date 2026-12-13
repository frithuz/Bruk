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
