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

    fn action(&self, title: &str) -> (u32, bool) {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find_map(|item| match item {
                MenuItem::Action(a) if a.label == title => Some((a.id, a.enabled)),
                _ => None,
            })
            .expect(title)
    }

    pub fn enabled(&self, title: &str) -> bool {
        self.action(title).1
    }

    pub fn choose(&self, app: &mut App, title: &str) {
        app.wait_until_idle().unwrap();
        let (id, enabled) = self.action(title);
        assert!(enabled, "{title} is disabled");
        assert_ne!(id, 0);
        app.engine().control().dispatch_event(
            ROOT_ID,
            EventKind::Menu,
            EventPayload::Map(vec![("id", PayloadValue::Number(id.into()))]),
        );
        app.settle();
    }
}
