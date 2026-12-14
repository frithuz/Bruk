//! What modules add to Bruk's window (`toolbar.item`, `statusbar.item`, BRUK-82), drawn with
//! Bruk's own controls: toolbar buttons at the trailing end of the header, and short texts in the
//! footer bar, which run a command or open one of the module's views in a popover above them
//! (BRUK-83). Each carries the module's badge, and its tooltip names the module.

use crate::controls::button;
use factory_module_api::{agent::IconRef, commands::CommandSource};
use factory_store::{self as store, ModuleStatusItem, ModuleToolbarAction, ModuleToolbarItem};
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use nsh_base::popover;
use nsh_core::{
    element::{
        ImageSrc, Interactive,
        desktop::{MenuItem, popup_menu},
    },
    prelude::*,
};

/// The widest a toolbar button's title grows: a longer one is cut with an ellipsis, so it leaves
/// the header's other controls in the window (BRUK-237).
const TOOLBAR_TITLE_MAX_WIDTH: f32 = 160.0;
/// The widest a status bar item's text grows: a longer one is cut with an ellipsis (BRUK-237).
const STATUS_TEXT_MAX_WIDTH: f32 = 200.0;

/// A test id made of `parts`: lowercase letters, digits and `-`.
pub fn chrome_test_id(prefix: &str, module: &str, id: &str) -> String {
    let clean = |text: &str| {
        text.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect::<String>()
    };
    format!("{prefix}-{}-{}", clean(module), clean(id))
}

/// A module's icon: one of Bruk's own by name, its SVG drawn in `color`, or its monogram.
pub fn module_icon(icon: &IconRef, size: f32, color: AdaptiveColor) -> AnyElement {
    match icon {
        IconRef::Named { name } => named_icon(name, size, color),
        IconRef::SvgTemplate { svg } => nsh_core::element::svg(ImageSrc::svg_markup(svg))
            .w(px(size))
            .h(px(size))
            .flex_shrink_0()
            .text_color(color)
            .into_element(),
        IconRef::Monogram { text } => monogram(text, size, color),
        _ => monogram("?", size, color),
    }
}

fn monogram(letters: &str, size: f32, color: AdaptiveColor) -> AnyElement {
    view()
        .w(px(size + 2.0))
        .h(px(size + 2.0))
        .rounded(px(4.0))
        .bg(palette::subtle_surface_bg())
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .child(
            text(letters.trim().to_uppercase())
                .text_size(px((size * 0.62).max(8.0)))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color),
        )
        .into_element()
}

/// One of Bruk's icons a module may name (`IconRef::Named`); a name Bruk doesn't have shows as
/// its first letter.
fn named_icon(name: &str, size: f32, color: AdaptiveColor) -> AnyElement {
    match name {
        "sync" | "refresh" => icons::sync_arrows(color).into_element(),
        "play" | "run" => icons::play_filled(color).into_element(),
        "stop" => icons::stop_square(color).into_element(),
        "pause" => icons::pause(color).into_element(),
        "search" => icons::search(color).into_element(),
        "edit" | "pencil" => icons::pencil(color).into_element(),
        "settings" | "gear" => icons::settings_gear(size, color).into_element(),
        "branch" | "git-branch" => icons::git_branch(color).into_element(),
        "pull-request" | "git-pr" => icons::git_pr(color).into_element(),
        "diff" | "git-diff" => icons::git_diff(color).into_element(),
        "commit" | "git-commit" => icons::git_commit(color).into_element(),
        "link" | "external-link" => icons::external_link(color).into_element(),
        "info" => icons::info_circle(color).into_element(),
        "alert" | "warning" => icons::alert_circle(color).into_element(),
        "check" => icons::check(color).into_element(),
        "globe" => icons::globe(color).into_element(),
        "terminal" => icons::terminal_prompt(color).into_element(),
        "clock" => icons::clock_progress(size, color).into_element(),
        "chat" => icons::chat_bubbles(size, color).into_element(),
        "module" | "puzzle" => icons::module_puzzle(size, color).into_element(),
        other => monogram(
            &other.chars().next().unwrap_or('?').to_string(),
            size,
            color,
        ),
    }
}

/// The tooltip of something a module added: what it says, and the module it comes from.
fn module_tooltip(module_name: &str, says: &str) -> AnyElement {
    view()
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(6.0))
        .bg(palette::card_bg())
        .border_1()
        .border_color(palette::border_color())
        .gap(px(2.0))
        .child(
            text(says.to_owned())
                .text_size(px(11.5))
                .text_color(palette::text_primary()),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(icons::module_puzzle(10.0, palette::text_muted()))
                .child(
                    text(format!("From the {module_name} module"))
                        .text_size(px(10.5))
                        .text_color(palette::text_muted()),
                ),
        )
        .into_element()
}

/// The modules' toolbar items whose `when` holds, for the trailing end of a header toolbar.
pub fn module_toolbar_items() -> impl IntoElement {
    dynamic(|| {
        let items = store::module_toolbar_items();
        let mut row = view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .window_drag(false);
        if !items.is_empty() {
            row = row.ml(px(10.0));
        }
        for item in items {
            row = row.child(toolbar_button(item));
        }
        row
    })
}

fn toolbar_button(item: ModuleToolbarItem) -> impl IntoElement {
    let label = format!("{} ({})", item.title, item.module_name);
    let tooltip = module_tooltip(
        &item.module_name,
        item.tooltip.as_deref().unwrap_or(&item.title),
    );
    let enabled = match &item.action {
        ModuleToolbarAction::Command { enabled, .. } => *enabled,
        ModuleToolbarAction::Menu(entries) => entries.iter().any(|entry| entry.enabled),
    };
    let is_menu = matches!(item.action, ModuleToolbarAction::Menu(_));
    let action = item.action.clone();
    let mut content = view().flex_row().items_center().gap(px(6.0));
    if let Some(icon) = &item.icon {
        content = content.child(module_icon(icon, 13.0, palette::text_secondary()));
    }
    content = content
        .child(
            text(item.title.clone())
                .shrink_and_truncate()
                .max_w(px(TOOLBAR_TITLE_MAX_WIDTH))
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
        .child(icons::module_puzzle(11.0, palette::text_muted()));
    if is_menu {
        content = content.child(icons::chevron_down(palette::text_muted()));
    }
    let button = button()
        .test_id(&chrome_test_id("module-toolbar", &item.module_id, &item.id))
        .accessibility_label(label)
        .disabled(!enabled)
        .on_press(move || match &action {
            ModuleToolbarAction::Command { reference, .. } => {
                store::run_module_command(reference, CommandSource::Toolbar);
            }
            ModuleToolbarAction::Menu(entries) => {
                let items = entries
                    .iter()
                    .map(|entry| {
                        let reference = entry.reference.clone();
                        let mut item = MenuItem::new(entry.title.clone())
                            .disabled(!entry.enabled)
                            .on_select(move || {
                                store::run_module_command(&reference, CommandSource::Toolbar);
                            });
                        if let Some(shortcut) = &entry.shortcut {
                            item = item.shortcut(shortcut.as_str());
                        }
                        item
                    })
                    .collect();
                drop(popup_menu(items));
            }
        })
        .h(px(30.0))
        .px(px(11.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        // Not `items_center`: the content fills the button, which is as wide as it. Centred, it
        // would be laid out at its title's whole width, past the button's edges, instead of with
        // the title cut at its widest (BRUK-237).
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .disabled_style(|s| s.opacity(0.5))
        .child(content);
    view().tooltip(tooltip).child(button)
}

/// The modules' status bar items whose `when` holds, for the footer bar. They are drawn again only
/// when they change, so an open popover stays open while the rest of the window changes (a line in
/// the status bar, a run's progress). Each text is cut with an ellipsis past
/// [`STATUS_TEXT_MAX_WIDTH`], and in a footer too narrow for all of them they give up room, cut
/// shorter still, rather than run past the window's edge (BRUK-237).
pub fn module_status_items() -> impl IntoElement {
    let items = computed(store::module_statusbar_items);
    dynamic(move || {
        let mut row = view()
            .test_id("module-status-items")
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .flex_row()
            .items_center()
            .gap(px(12.0));
        for item in items.get() {
            row = row.child(status_item(item));
        }
        row
    })
}

fn status_item(item: ModuleStatusItem) -> AnyElement {
    let tooltip = module_tooltip(
        &item.module_name,
        item.tooltip.as_deref().unwrap_or(&item.text),
    );
    let mut content = view().flex_row().items_center().gap(px(5.0));
    if let Some(icon) = &item.icon {
        content = content.child(module_icon(icon, 11.0, palette::text_muted()));
    }
    content = content.child(
        text(item.text.clone())
            .shrink_and_truncate()
            .max_w(px(STATUS_TEXT_MAX_WIDTH))
            .text_size(px(11.0))
            .text_color(palette::text_secondary()),
    );
    // Gives up room in a full footer, cutting its text shorter.
    let shrinking = || view().flex_shrink(1.0).min_w(px(0.0));
    if let Some((view_id, title)) = item.view.clone() {
        return shrinking()
            .tooltip(tooltip)
            .child(status_popover(&item, content, view_id, title))
            .into_element();
    }
    let command = item.command.clone();
    let button = button()
        .test_id(&chrome_test_id("module-status", &item.module_id, &item.id))
        .accessibility_label(format!("{} ({})", item.text, item.module_name))
        .disabled(command.is_none())
        .on_press(move || {
            if let Some(reference) = &command {
                store::run_module_command(reference, CommandSource::StatusBar);
            }
        })
        .px(px(4.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(content);
    shrinking().tooltip(tooltip).child(button).into_element()
}

/// A status bar item that opens its module's view in a popover above it. The view is drawn each
/// time the popover opens, and again while it is open when the module or the window asks.
fn status_popover(
    item: &ModuleStatusItem,
    content: View,
    view_id: String,
    title: String,
) -> AnyElement {
    let module = item.module_id.clone();
    let trigger = view()
        .test_id(&chrome_test_id("module-status", &item.module_id, &item.id))
        .accessible(true)
        .role(AccessibilityRole::Button)
        .label(format!(
            "{} ({}): show {title}",
            item.text, item.module_name
        ))
        .px(px(4.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(content);
    let (open_module, open_view) = (module.clone(), view_id.clone());
    let (close_module, close_view) = (module.clone(), view_id.clone());
    popover()
        .placement(Placement::Top)
        .align(Align::End)
        .offset(px(6.0))
        .popup_class("rounded-lg shadow-md")
        .on_open(move || store::show_module_view(&open_module, &open_view))
        .on_close(move || store::hide_module_view(&close_module, &close_view))
        .trigger(trigger)
        .child(
            view()
                .w(px(380.0))
                .max_h(px(520.0))
                .child(scroll().child(crate::module_view::module_view_card(module, view_id))),
        )
        .into_element()
}
