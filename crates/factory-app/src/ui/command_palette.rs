//! The command palette (⌘K, BRUK-82): a search over Bruk's own commands and the commands of the
//! modules that are on, from any page. Bruk's come first, available where their menu items are;
//! the modules' follow under *From modules*, each with its module's name, where their `when`
//! holds, after a "Switch to … tab" for each of the run view's module tabs (BRUK-84). Up and Down
//! move the highlight, Return runs it, and Escape clears the search or closes the palette.
//! Each row stays in place as the list changes around it (BRUK-256).

use std::rc::Rc;

use factory_module_api::commands::CommandSource;
use factory_ui_common::controls::button;
use factory_ui_kit::long_text::TextInRow;
use factory_workflows::RunDetailTab;
use nsh_base::{CommandEntry, CommandItem, command, dialog};
use nsh_core::prelude::*;

use super::{icons, palette};
use crate::{commands::builtin_commands, menu::current_menu_snapshot, store};

/// One command the palette lists.
struct Row {
    shown: RowShown,
    run: Rc<dyn Fn()>,
}

#[derive(Clone, PartialEq)]
struct RowShown {
    id: String,
    test_id: String,
    title: String,
    description: String,
    /// The module it comes from; `None` for Bruk's own.
    module_name: Option<String>,
    shortcut: Option<String>,
}

/// What the palette lists for `query`: Bruk's commands, then the modules'.
fn rows(query: &str) -> Vec<Row> {
    let query = query.trim().to_lowercase();
    let snapshot = current_menu_snapshot();
    let mut rows: Vec<Row> = builtin_commands(&snapshot)
        .into_iter()
        .filter(|command| command.matches_query(&query))
        .map(|command| Row {
            shown: RowShown {
                id: command.id.to_owned(),
                test_id: format!("palette-{}", command.id),
                title: command.title.to_owned(),
                description: String::new(),
                module_name: None,
                shortcut: command.shortcut_label(),
            },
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
            shown: RowShown {
                id: format!("tab:{}", tab.reference()),
                test_id: factory_ui_common::module_chrome::chrome_test_id(
                    "palette-tab",
                    &tab.module_id,
                    &tab.view_id,
                ),
                title,
                description: String::new(),
                module_name: Some(tab.module_name.clone()),
                shortcut: None,
            },
            run: Rc::new(move || store::set_workflow_run_tab(target.clone())),
        });
    }
    for command in store::available_module_commands() {
        if !command.matches_query(&query) {
            continue;
        }
        let reference = command.reference.clone();
        rows.push(Row {
            shown: RowShown {
                id: format!("command:{reference}"),
                test_id: factory_ui_common::module_chrome::chrome_test_id(
                    "palette-module",
                    &command.module_id,
                    &command.reference,
                ),
                title: command.title.clone(),
                description: command.description.clone(),
                module_name: Some(command.module_name.clone()),
                shortcut: command.shortcut_label(),
            },
            run: Rc::new(move || store::run_module_command(&reference, CommandSource::Palette)),
        });
    }
    rows
}

impl RowShown {
    fn item(&self) -> CommandItem {
        match &self.module_name {
            Some(module) => CommandItem::new(self.id.clone(), format!("{} ({module})", self.title))
                .group("From modules"),
            None => CommandItem::new(self.id.clone(), self.title.clone()),
        }
    }
}

fn close() {
    store::set_command_palette_open(false);
}

pub(crate) fn command_palette() -> impl IntoElement {
    let query = signal(SharedString::default());
    // Bruk matches command aliases, module names, descriptions and keywords.
    // Keep the rows stable across unrelated updates, but resolve a command
    // against the current window when it is actually invoked.
    let listed = computed(move || {
        rows(&query.get())
            .into_iter()
            .map(|row| row.shown)
            .collect::<Vec<_>>()
    });
    let commands = command()
        .accessibility_label("Commands")
        .search_accessibility_label("Search commands")
        .filterable(false)
        .auto_focus(true)
        .query(move || Some(query.get()))
        .on_query_change(move |q: &SharedString| query.set(q.clone()))
        .on_cancel(close)
        .items(move || listed.with(|rows| rows.iter().map(RowShown::item).collect::<Vec<_>>()))
        .on_select(move |id: &SharedString| {
            if let Some(row) = rows(&query.get_untracked())
                .into_iter()
                .find(|r| r.shown.id == id.as_str())
            {
                close();
                (row.run)();
            }
        })
        .placeholder("Search Bruk's commands and the modules'…")
        .search_bar_class("flex-row items-center gap-2 mb-2")
        .search_class("flex-1 min-w-0 rounded-md px-2 py-1.5 text-sm bg-muted text-foreground border border-transparent focus:border-primary")
        .search_prefix(icons::search(palette::text_muted()))
        .search_suffix(
            button()
                .accessibility_label("Close Command Palette")
                .on_press(close)
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text("Esc")
                        .text_size(px(11.0))
                        .text_color(palette::text_muted()),
                ),
        )
        .empty(
            text(move || format!("No commands match “{}”.", query.get().trim()))
                .text_size(px(12.0))
                .text_color(palette::text_muted())
                .py(px(6.0)),
        )
        .list_class("max-h-[340px]")
        .separator(false)
        .render_group(|group: &nsh_base::CommandGroup| {
            view()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .pt(px(6.0))
                .pb(px(2.0))
                .px(px(4.0))
                .child(icons::module_puzzle(11.0, palette::text_muted()))
                .child(
                    text(group.heading.clone())
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_muted()),
                )
        })
        .item_class("rounded-md focus:bg-accent")
        .render_item(move |entry: &CommandEntry| {
            let id = entry.id.clone();
            let row = computed(move || {
                listed.with(|rows| rows.iter().find(|r| r.id == id.as_str()).cloned())
            });
            dynamic(move || row.with(|r| r.as_ref().map(palette_row)))
        });
    dialog()
        .label("Command Palette")
        .animation(nsh_core::ModalAnimation::None)
        .on_cancel(close)
        .child(
            view()
                .flex_1()
                .p(px(22.0))
                .items_center()
                .bg(rgba(0x00000055))
                .child(
                    view()
                        .test_id("command-palette")
                        .mt(px(34.0))
                        .w_full()
                        .max_w(px(680.0))
                        .p(px(12.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(palette::card_selected_border())
                        .bg(palette::card_bg())
                        .child(commands),
                ),
        )
}

/// What a command's row says: its title over its description, then its module and its shortcut.
fn palette_row(row: &RowShown) -> View {
    let mut title = view().gap(px(1.0)).flex_1().min_w(px(0.0)).child(
        text(row.title.clone())
            .number_of_lines(2u32)
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_primary()),
    );
    if !row.description.is_empty() {
        title = title.child(
            text(row.description.clone())
                .number_of_lines(3u32)
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        );
    }
    let mut trailing = view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .max_w(px(240.));
    if let Some(module) = &row.module_name {
        trailing = trailing.child(
            view()
                .flex_row()
                .flex_shrink(1.0)
                .min_w(px(0.))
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
                        .shrink_and_truncate()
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
    view()
        .test_id(&row.test_id)
        .px(px(9.0))
        .py(px(6.0))
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(title)
        .child(trailing)
}
