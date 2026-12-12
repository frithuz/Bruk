//! Bruk's main window, for what brings it forward, closes it or reads its state from outside it: the
//! menus, the menu bar item, the Inbox.
//!
//! An nsh app declares each window it shows, the main one included, and its root renders into a
//! host that never shows. nsh's own `main_window()` is that host: asking it to focus, close or
//! change mode does nothing, and its state isn't the main window's. So the main window's content
//! hands over the window it's in as it's drawn, and [`main_window`] gives that.

use nsh_core::element::desktop::{self, WindowRef, current_window};
use nsh_core::prelude::*;

/// The id Bruk's main window opens under: nsh keeps the window's place under it, and the windows
/// that belong to it name it as their parent.
pub const MAIN_WINDOW_ID: &str = "main";

/// The main window, while it's open.
#[derive(Clone, Default)]
struct MainWindow(Option<WindowRef>);

fn open_main_window() -> Signal<MainWindow> {
    global::<MainWindow>()
}

/// Hands over the window around the caller as the main one, until the caller's content goes. The
/// main window's content calls it as it's drawn.
pub fn hand_over_main_window() {
    let open = open_main_window();
    open.set(MainWindow(Some(current_window())));
    cleanup(move || {
        open.try_set(MainWindow::default());
    });
}

/// Bruk's main window. Reading it, or its state, in what follows signals follows the window. While
/// it isn't open, as when Bruk quits, what it's asked to do does nothing.
pub fn main_window() -> WindowRef {
    open_main_window()
        .with(|main| main.0.clone())
        .unwrap_or_else(desktop::main_window)
}
