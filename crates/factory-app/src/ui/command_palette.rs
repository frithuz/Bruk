//! The command palette (⌘K, BRUK-82): a search over Bruk's own commands and the commands of the
//! modules that are on, from any page. Bruk's come first, available where their menu items are;
//! the modules' follow under *From modules*, each with its module's name, where their `when`
//! holds, after a "Switch to … tab" for each of the run view's module tabs (BRUK-84). Up and Down
//! move the highlight, Return runs it, and Escape closes the palette.

use std::rc::Rc;

use factory_module_api::commands::CommandSource;
use factory_workflows::RunDetailTab;
use nsh_base::{button, input};
use nsh_core::{
    element::{KeyOptions, on_key_with},
    keymap::When,
    prelude::*,
};

use super::{icons, palette};
use crate::{commands::builtin_commands, menu::current_menu_snapshot, store};

/// One command the palette lists.
#[derive(Clone)]
struct Row {
    test_id: String,
    title: String,
    description: String,
    /// The module it comes from; `None` for Bruk's own.
    module_name: Option<String>,
    shortcut: Option<String>,
    run: Rc<dyn Fn()>,
}

/// What the palette lists for `query`: Bruk's commands, then the modules'.
fn rows(query: &str) -> Vec<Row> {
    let query = query.trim().to_lowercase();
    let snapshot = current_menu_snapshot();
    let mut rows: Vec<Row> = builtin_commands(&snapshot)
        .into_iter()
        .filter(|command| command.matches_query(&query))
        .map(|command| Row {
            test_id: format!("palette-{}", command.id),
            title: command.title.to_owned(),
            description: String::new(),
            module_name: None,
            shortcut: command.shortcut_label(),
            run: Rc::new(command.run),
        })
        .collect();
    // The modules' run view tabs, under their modules, beside Bruk's "Switch to Diff tab".
    for tab in store::module_run_tabs() {
        let title = format!("Switch to {} tab", tab.title);
        if !tab.available
            || !(query.is_empty()
                || title.to_lowercase().contains(&query)
                || tab.module_name.to_lowercase().contains(&query))
        {
            continue;
        }
        let target = RunDetailTab::Module(tab.reference());
        rows.push(Row {
            test_id: factory_ui_common::module_chrome::chrome_test_id(
                "palette-tab",
                &tab.module_id,
                &tab.view_id,
            ),
            title,
            description: String::new(),
            module_name: Some(tab.module_name.clone()),
            shortcut: None,
            run: Rc::new(move || store::set_workflow_run_tab(target.clone())),
        });
    }
    for command in store::available_module_commands() {
        if !command.matches_query(&query) {
            continue;
        }
        let reference = command.reference.clone();
        rows.push(Row {
            test_id: factory_ui_common::module_chrome::chrome_test_id(
                "palette-module",
                &command.module_id,
                &command.reference,
            ),
            title: command.title.clone(),
            description: command.description.clone(),
            module_name: Some(command.module_name.clone()),
            shortcut: command.shortcut_label(),
            run: Rc::new(move || store::run_module_command(&reference, CommandSource::Palette)),
        });
    }
    rows
}

fn choose(row: &Row) {
    store::set_command_palette_open(false);
    (row.run)();
}

fn always() -> KeyOptions {
    KeyOptions {
        when: When::Always,
        ..KeyOptions::default()
    }
}

/// The palette, drawn while it is open.
pub(crate) fn command_palette() -> impl IntoElement {
    let query = signal(String::new());
    let highlighted = signal(0usize);
    let current = move || query.with_untracked(String::clone);
    on_key_with("escape", always(), |_| {
        store::set_command_palette_open(false)
    });
    on_key_with("down", always(), move |_| {
        let count = rows(&current()).len();
        if count > 0 {
            highlighted.update(|at| *at = (*at + 1) % count);
        }
    });
    on_key_with("up", always(), move |_| {
        let count = rows(&current()).len();
        if count > 0 {
            highlighted.update(|at| *at = (*at + count - 1) % count);
        }
    });

    view()
        .test_id("command-palette")
        .mx(px(22.0))
        .mt(px(12.0))
        .mb(px(4.0))
        .p(px(12.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::card_selected_border())
        .bg(palette::card_bg())
        .gap(px(8.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(icons::search(palette::text_muted()))
                .child(
                    input()
                        .test_id("command-palette-input")
                        .auto_focus(true)
                        .value(move || query.get())
                        .on_change(move |value: &str| {
                            query.set(value.to_owned());
                            highlighted.set(0);
                        })
                        .on_submit(move |_: &str| {
                            let rows = rows(&current());
                            let at = highlighted.with_untracked(|at| *at);
                            if let Some(row) = rows.get(at).or(rows.first()) {
                                choose(row);
                            }
                        })
                        .placeholder("Search Bruk's commands and the modules'…")
                        .flex_1()
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(palette::subtle_surface_bg())
                        .text_color(palette::text_primary()),
                )
                .child(
                    button()
                        .accessibility_label("Close Command Palette")
                        .on_press(|| store::set_command_palette_open(false))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(
                            text("Esc")
                                .text_size(px(11.0))
                                .text_color(palette::text_muted()),
                        ),
                ),
        )
        .child(scroll().max_h(px(340.0)).child(dynamic(move || {
            let filter = query.get();
            let rows = rows(&filter);
            let lit = highlighted.get().min(rows.len().saturating_sub(1));
            let mut list = view().gap(px(2.0));
            if rows.is_empty() {
                return list
                    .child(
                        text(format!("No commands match “{}”.", filter.trim()))
                            .text_size(px(12.0))
                            .text_color(palette::text_muted())
                            .py(px(6.0)),
                    )
                    .into_element();
            }
            let mut modules_started = false;
            for (index, row) in rows.into_iter().enumerate() {
                if row.module_name.is_some() && !modules_started {
                    modules_started = true;
                    list = list.child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .pt(px(6.0))
                            .pb(px(2.0))
                            .px(px(4.0))
                            .child(icons::module_puzzle(11.0, palette::text_muted()))
                            .child(
                                text("From modules")
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::text_muted()),
                            ),
                    );
                }
                list = list.child(palette_row(row, index == lit));
            }
            list.into_element()
        })))
}

fn palette_row(row: Row, highlighted: bool) -> impl IntoElement {
    let mut title = view().gap(px(1.0)).flex_1().min_w(px(0.0)).child(
        text(row.title.clone())
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_primary()),
    );
    if !row.description.is_empty() {
        title = title.child(
            text(row.description.clone())
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        );
    }
    let mut trailing = view().flex_row().items_center().gap(px(8.0));
    if let Some(module) = &row.module_name {
        trailing = trailing.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .px(px(5.5))
                .py(px(1.0))
                .rounded(px(4.5))
                .bg(palette::subtle_surface_bg())
                .border_1()
                .border_color(palette::divider_color())
                .child(icons::module_puzzle(10.0, palette::text_muted()))
                .child(
                    text(module.clone())
                        .text_size(px(10.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_muted()),
                ),
        );
    }
    if let Some(shortcut) = &row.shortcut {
        trailing = trailing.child(
            text(shortcut.clone())
                .text_size(px(11.0))
                .tabular_nums()
                .text_color(palette::text_muted()),
        );
    }
    let label = match &row.module_name {
        Some(module) => format!("{} ({module})", row.title),
        None => row.title.clone(),
    };
    let run = row.clone();
    button()
        .test_id(&row.test_id)
        .accessibility_label(label)
        .on_press(move || choose(&run))
        .px(px(9.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .bg(if highlighted {
            palette::subtle_surface_bg()
        } else {
            palette::card_bg()
        })
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(title)
        .child(trailing)
}
