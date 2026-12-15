use super::App;
use nsh_core::{
    Command, EventKind, EventPayload, MountItem, PayloadValue, ROOT_ID,
    desktop::{DesktopCommand, MenuItem},
};
use std::sync::{Arc, Mutex};

// Headless exposes menu shortcuts and context menus. For an unbound
// application menu item, act on the very menu sent to the platform.
#[derive(Default, Clone)]
pub struct ApplicationMenu(Arc<Mutex<Vec<MenuItem>>>);

impl ApplicationMenu {
    pub fn watch(app: &mut App, name: &'static str) -> Self {
        let menu = Self::default();
        let menus = menu.clone();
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
                            && label == name
                        {
                            menus.0.lock().unwrap().clone_from(items);
                        }
                    }
                }
            }
        });
        menu
    }

    pub fn choose(&self, app: &mut App, title: &str) {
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
