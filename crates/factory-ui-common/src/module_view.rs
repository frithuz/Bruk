//! Modules' views (BRUK-83): a module's declarative [`ViewDocument`] drawn with Bruk's own
//! controls, in the window's light or dark appearance and its fonts, every part labelled for
//! VoiceOver.
//!
//! [`module_view_card`] draws one view in a card that names its module with Bruk's module badge.
//! The card holds whatever happens to the view: while it is first drawn it says so, and when its
//! module fails (an error, a panic, a document Bruk can't draw) the card shows the error and a
//! *Try Again* button in place of the view, or above what it showed last, and nothing outside the
//! card is touched.
//!
//! Test ids start with the card's, `module-view-<module>-<view>` ([`module_view_test_id`]):
//! `-badge` is the module badge, `-error` the error and `-retry` its button, and
//! `-action-<action id>` each control. A pop-up menu's options are a native menu.

use std::rc::Rc;

use crate::controls::button;
use factory_module_api::views::{
    Axis, Badge, Button, ButtonStyle, Callout, CodeBlock, ColumnAlign, KeyValueList, Markdown,
    Metrics, ProgressBar, Select, Stack, Table, Text, TextStyle, Toggle, Tone, ViewActionValue,
    ViewDocument, ViewNode,
};
use factory_store::{self as store, ModuleView};
use factory_ui_kit::{
    icons,
    long_text::{TextInRow, label_value_row, mono_block},
    palette,
};
use nsh_core::{
    element::desktop::{MenuItem, popup_menu},
    prelude::*,
};

use crate::{
    markdown::untrusted_markdown,
    module_chrome::chrome_test_id,
    settings_form::{CONTROL_MAX_SHARE, card_divider, primary_button, secondary_button, switch},
};

/// The most of its row a module badge takes beside a title, so the title keeps some room in a
/// narrow place such as the sidebar, where a long module name is cut with an ellipsis instead.
const BADGE_MAX_SHARE: f32 = 0.6;

/// The width of a key-value list's key column where the list has room. In a narrow place, such as
/// the sidebar, the column gives up room so the values keep some ([`label_value_row`]).
const KEY_WIDTH: f32 = 120.0;

/// The most of its row a progress bar's amount takes beside its label, wrapping past it.
const AMOUNT_MAX_SHARE: f32 = 0.5;

/// The test id of the module `module`'s view `view`'s card.
pub fn module_view_test_id(module: &str, view: &str) -> String {
    chrome_test_id("module-view", module, view)
}

/// The module `module`'s view `view` in a card with its title and module badge, drawn from the
/// latest document its module drew. The caller says when it shows
/// ([`store::show_module_view`], [`store::hide_module_view`]), which has it drawn.
pub fn module_view_card(module: impl Into<String>, view: impl Into<String>) -> impl IntoElement {
    let (module, view) = (module.into(), view.into());
    dynamic(move || card(store::module_view(&module, &view)))
}

/// The view's document alone, without its card, for a place that has a frame of its own.
pub fn module_view_body(module: impl Into<String>, view: impl Into<String>) -> impl IntoElement {
    let (module, view) = (module.into(), view.into());
    dynamic(move || body(&store::module_view(&module, &view)))
}

fn card(shown: ModuleView) -> AnyElement {
    let id = module_view_test_id(&shown.module_id, &shown.view_id);
    view_card_frame(&id)
        .child(header(&shown, &id))
        .child(card_divider())
        .child(view_card_content().child(body(&shown)))
        .into_element()
}

fn view_card_frame(id: &str) -> View {
    view()
        .test_id(id)
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
}

fn view_card_content() -> View {
    view().px(px(14.0)).py(px(12.0))
}

fn header(shown: &ModuleView, id: &str) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .px(px(14.0))
        .py(px(9.0))
        .child(
            view()
                .accessible(true)
                .role(AccessibilityRole::Header)
                .flex_1()
                .min_w(px(0.0))
                .child(
                    text(shown.title.clone())
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                ),
        )
        .child(module_badge(&shown.module_name, &format!("{id}-badge")))
}

/// Bruk's module badge: the module's name beside the module icon, so people can tell what a
/// module drew from what Bruk does itself.
///
/// It keeps its whole width beside a title, up to [`BADGE_MAX_SHARE`] of its row: a module name
/// too long for that is cut with an ellipsis, so a title beside it, which takes the rest of the
/// row, keeps some room even in the sidebar.
pub fn module_badge(module_name: &str, test_id: &str) -> impl IntoElement {
    view()
        .test_id(test_id)
        .accessible(true)
        .label(format!("From the {module_name} module"))
        .max_w(relative(BADGE_MAX_SHARE))
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .px(px(7.0))
        .py(px(2.0))
        .rounded_full()
        .bg(palette::tag_pill_bg())
        .child(icons::module_puzzle(10.0, palette::text_muted()))
        .child(
            text(module_name.to_owned())
                .shrink_and_truncate()
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
}

fn body(shown: &ModuleView) -> AnyElement {
    let id = module_view_test_id(&shown.module_id, &shown.view_id);
    let mut column = view().gap(px(10.0));
    if let Some(error) = &shown.error {
        column = column.child(error_box(shown, error, &id));
    }
    match &shown.document {
        Some(document) => {
            let draw = Rc::new(Draw {
                module: shown.module_id.clone(),
                view: shown.view_id.clone(),
                prefix: id,
                busy: shown.action_running.is_some(),
            });
            column = column.child(draw.document(document));
        }
        None if shown.error.is_none() => {
            column = column.child(
                text("Loading\u{2026}")
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
            );
        }
        None => {}
    }
    column.into_element()
}

/// The view's error, in its card: what went wrong and a way to try again.
fn error_box(shown: &ModuleView, error: &str, id: &str) -> impl IntoElement {
    let (module, view_id) = (shown.module_id.clone(), shown.view_id.clone());
    let headline = if shown.document.is_some() {
        format!("{} couldn't update this view", shown.module_name)
    } else {
        format!("{} couldn't show this view", shown.module_name)
    };
    let retry = secondary_button(
        if shown.loading {
            "Trying Again\u{2026}".to_owned()
        } else {
            "Try Again".to_owned()
        },
        move || store::redraw_module_view(&module, &view_id),
    )
    .test_id(&format!("{id}-retry"))
    .accessibility_label("Try Again")
    .disabled(shown.loading);
    view()
        .test_id(&format!("{id}-error"))
        .accessible(true)
        .role(AccessibilityRole::Alert)
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .p(px(11.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::destructive_text())
        .bg(palette::card_inset_bg())
        .child(icons::alert_circle(palette::destructive_text()))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(4.0))
                .child(
                    text(headline)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(error.to_owned())
                        .text_size(px(12.0))
                        .text_color(palette::text_secondary()),
                )
                .child(view().flex_row().pt(px(4.0)).child(retry)),
        )
}

/// Draws one document's nodes, its controls calling the view's module back.
struct Draw {
    module: String,
    view: String,
    prefix: String,
    /// One of the view's controls is being handled: the others wait.
    busy: bool,
}

impl Draw {
    fn document(self: &Rc<Self>, document: &ViewDocument) -> AnyElement {
        let mut column = view().gap(px(10.0));
        for node in &document.nodes {
            column = column.child(self.node(node));
        }
        column.into_element()
    }

    fn act(self: &Rc<Self>, action_id: &str, value: ViewActionValue) -> impl Fn() + 'static {
        let (module, shown, action_id) =
            (self.module.clone(), self.view.clone(), action_id.to_owned());
        move || store::use_module_view_control(&module, &shown, &action_id, value.clone())
    }

    fn control_id(&self, action_id: &str) -> String {
        format!("{}-action-{action_id}", self.prefix)
    }

    fn node(self: &Rc<Self>, node: &ViewNode) -> AnyElement {
        match node {
            ViewNode::Stack(stack) => self.stack(stack),
            ViewNode::KeyValueList(list) => key_values(list),
            ViewNode::Metrics(metrics) => metrics_row(metrics),
            ViewNode::Table(table) => table_view(table),
            ViewNode::ProgressBar(progress) => progress_bar(progress),
            ViewNode::Badge(badge) => badge_pill(badge).into_element(),
            ViewNode::Callout(callout) => callout_box(callout),
            ViewNode::Text(t) => text_node(t),
            ViewNode::Markdown(markdown) => markdown_node(markdown),
            ViewNode::CodeBlock(code) => code_block(code),
            ViewNode::Toggle(toggle) => self.toggle(toggle),
            ViewNode::Button(b) => self.button(b),
            ViewNode::Select(select) => self.select(select),
            ViewNode::Divider => card_divider().into_element(),
            // A node this Bruk doesn't know yet: nothing, rather than the whole view.
            _ => view().into_element(),
        }
    }

    fn stack(self: &Rc<Self>, stack: &Stack) -> AnyElement {
        if !matches!(stack.axis, Axis::Horizontal) {
            let mut column = view().gap(px(8.0));
            for child in &stack.children {
                column = column.child(self.node(child));
            }
            return column.into_element();
        }
        // The children go on to more lines when they don't fit beside each other, and one too wide
        // for a line of its own shrinks to the line, its text wrapping or cut there.
        let mut row = view().flex_row().flex_wrap().items_center().gap(px(10.0));
        for child in &stack.children {
            row = row.child(
                view()
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .child(self.node(child)),
            );
        }
        row.into_element()
    }

    fn toggle(self: &Rc<Self>, toggle: &Toggle) -> AnyElement {
        let press = self.act(
            &toggle.action_id,
            ViewActionValue::Toggle { on: !toggle.on },
        );
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            // A long label wraps beside the switch, which keeps its size.
            .child(
                text(toggle.label.clone())
                    .shrink_and_wrap()
                    .text_size(px(12.5))
                    .text_color(palette::text_primary()),
            )
            .child(
                switch(toggle.label.clone(), toggle.on, press)
                    .test_id(&self.control_id(&toggle.action_id))
                    .disabled(toggle.disabled || self.busy),
            )
            .into_element()
    }

    fn button(self: &Rc<Self>, b: &Button) -> AnyElement {
        let press = self.act(&b.action_id, ViewActionValue::Press);
        let control = match b.style {
            ButtonStyle::Primary => primary_button(b.label.clone(), press),
            ButtonStyle::Destructive => destructive_button(b.label.clone(), press),
            _ => secondary_button(b.label.clone(), press),
        };
        // A label too long for the row wraps inside the button, which shrinks to the row.
        view()
            .flex_row()
            .child(
                control
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .test_id(&self.control_id(&b.action_id))
                    .accessibility_label(b.label.clone())
                    .disabled(b.disabled || self.busy),
            )
            .into_element()
    }

    fn select(self: &Rc<Self>, select: &Select) -> AnyElement {
        let shown = select.selected_option().map_or_else(
            || "Choose\u{2026}".to_owned(),
            |option| option.label.clone(),
        );
        let entries: Vec<MenuEntry> = select
            .options
            .iter()
            .map(|option| MenuEntry {
                label: option.label.clone(),
                chosen: select.selected.as_deref() == Some(option.value.as_str()),
                choose: Rc::new(self.act(
                    &select.action_id,
                    ViewActionValue::Select {
                        value: option.value.clone(),
                    },
                )),
            })
            .collect();
        let pop_up = button()
            .test_id(&self.control_id(&select.action_id))
            .accessibility_label(format!("{}: {shown}", select.label))
            .disabled(select.disabled || self.busy)
            .on_press(move || {
                let items = entries
                    .iter()
                    .map(|entry| {
                        let choose = Rc::clone(&entry.choose);
                        MenuItem::new(entry.label.clone())
                            .checked(entry.chosen)
                            .on_select(move || choose())
                    })
                    .collect();
                drop(popup_menu(items));
            })
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .max_w(relative(CONTROL_MAX_SHARE))
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .h(px(26.0))
            .px(px(9.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .active(|s| s.opacity(0.8))
            .disabled_style(|s| s.opacity(0.5))
            .child(
                text(shown)
                    .shrink_and_truncate()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            )
            .child(icons::chevron_down(palette::text_muted()));
        // The label takes the room the pop-up leaves it and wraps there; the pop-up keeps its
        // width up to its share of the row, past which its text is cut and its chevron stays.
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                text(select.label.clone())
                    .shrink_and_wrap()
                    .flex_1()
                    .text_size(px(12.5))
                    .text_color(palette::text_primary()),
            )
            .child(pop_up)
            .into_element()
    }
}

/// One option of a pop-up menu, as its native menu lists it.
struct MenuEntry {
    label: String,
    /// The option the pop-up menu shows, checked in the menu.
    chosen: bool,
    choose: Rc<dyn Fn()>,
}

fn destructive_button(label: String, on_press: impl Fn() + 'static) -> nsh_base::ButtonElement {
    button()
        .on_press(on_press)
        .px(px(12.0))
        .py(px(5.5))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::destructive_text())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .disabled_style(|s| s.opacity(0.5))
        .child(
            text(label)
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::destructive_text()),
        )
}

/// The text color of a tone, for values, figures and rows.
fn tone_text(tone: Tone) -> AdaptiveColor {
    match tone {
        Tone::Success => palette::success_text(),
        Tone::Warning => palette::warning_text(),
        Tone::Error => palette::destructive_text(),
        Tone::Info => palette::link_blue(),
        _ => palette::text_primary(),
    }
}

fn text_node(t: &Text) -> AnyElement {
    let (size, weight, color) = match t.style {
        TextStyle::Heading => (14.0, FontWeight::SEMIBOLD, palette::text_primary()),
        TextStyle::Secondary => (12.0, FontWeight::NORMAL, palette::text_secondary()),
        TextStyle::Caption => (11.0, FontWeight::NORMAL, palette::text_muted()),
        _ => (12.5, FontWeight::NORMAL, palette::text_primary()),
    };
    let shown = text(t.text.clone())
        .text_size(px(size))
        .font_weight(weight)
        .text_color(color);
    if t.style == TextStyle::Heading {
        view()
            .accessible(true)
            .role(AccessibilityRole::Header)
            .child(shown)
            .into_element()
    } else {
        shown.into_element()
    }
}

/// Each key beside its value, the keys in a column [`KEY_WIDTH`] wide where there's room. In a
/// narrow place the column gives up room, down to a third of the row or its key on one line, and a
/// value too long for the rest wraps onto more lines.
fn key_values(list: &KeyValueList) -> AnyElement {
    let mut rows = view().gap(px(6.0));
    for item in &list.items {
        let mut row = label_value_row(item.key.clone(), text(item.value.clone()))
            .label_width(KEY_WIDTH)
            .value_color(tone_text(item.tone));
        if item.monospace {
            row = row.mono();
        }
        rows = rows.child(
            view()
                .accessible(true)
                .label(format!("{}: {}", item.key, item.value))
                .child(row),
        );
    }
    rows.into_element()
}

fn metrics_row(metrics: &Metrics) -> AnyElement {
    let mut row = view().flex_row().flex_wrap().gap(px(8.0));
    for metric in &metrics.items {
        let mut said = format!("{}: {}", metric.label, metric.value);
        // A tile too wide for its line shrinks to it, no narrower than 92 points, and its texts
        // wrap there.
        let mut tile = view()
            .flex_shrink(1.0)
            .min_w(px(92.0))
            .gap(px(2.0))
            .px(px(11.0))
            .py(px(9.0))
            .rounded(px(8.0))
            .bg(palette::card_inset_bg())
            .border_1()
            .border_color(palette::border_color())
            .child(
                text(metric.value.clone())
                    .text_size(px(18.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .tabular_nums()
                    .text_color(tone_text(metric.tone)),
            )
            .child(
                text(metric.label.clone())
                    .text_size(px(11.0))
                    .text_color(palette::text_muted()),
            );
        if let Some(detail) = &metric.detail {
            said.push_str(&format!(", {detail}"));
            tile = tile.child(
                text(detail.clone())
                    .text_size(px(11.0))
                    .text_color(palette::text_secondary()),
            );
        }
        row = row.child(tile.accessible(true).label(said));
    }
    row.into_element()
}

/// A table whose columns share its width. A cell's text too long for its column keeps to one line,
/// cut with an ellipsis: at its end, or in its middle in a monospace column, whose values (paths,
/// hashes, ids) have no place to break and whose ends matter. The row says every cell whole to
/// VoiceOver.
fn table_view(table: &Table) -> AnyElement {
    let cell =
        |content: String, align: ColumnAlign, monospace: bool, color: AdaptiveColor, bold| {
            let mut shown = text(content).text_size(px(12.0)).text_color(color);
            shown = if monospace {
                shown.shrink_and_truncate_middle().app_class("font-mono")
            } else {
                shown.shrink_and_truncate()
            };
            if bold {
                shown = shown.font_weight(FontWeight::SEMIBOLD);
            }
            // The text is as wide as its column, so it's cut at the column's edge, and a trailing
            // column's text sits at its right.
            if align == ColumnAlign::Trailing {
                shown = shown.text_right();
            }
            view().flex_1().min_w(px(0.0)).child(shown)
        };
    let mut header = view()
        .flex_row()
        .gap(px(10.0))
        .px(px(10.0))
        .py(px(6.0))
        .bg(palette::table_header_bg());
    for column in &table.columns {
        header = header.child(cell(
            column.title.clone(),
            column.align,
            false,
            palette::text_secondary(),
            true,
        ));
    }
    let mut grid = view()
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::border_color())
        .overflow_hidden()
        .child(header);
    if table.rows.is_empty()
        && let Some(empty) = &table.empty_text
    {
        grid = grid.child(card_divider()).child(
            view().px(px(10.0)).py(px(8.0)).child(
                text(empty.clone())
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
            ),
        );
    }
    for row in &table.rows {
        let said: Vec<String> = table
            .columns
            .iter()
            .zip(&row.cells)
            .map(|(column, value)| format!("{}: {value}", column.title))
            .collect();
        let mut line = view()
            .accessible(true)
            .label(said.join(", "))
            .flex_row()
            .gap(px(10.0))
            .px(px(10.0))
            .py(px(6.0));
        for (column, value) in table.columns.iter().zip(&row.cells) {
            line = line.child(cell(
                value.clone(),
                column.align,
                column.monospace,
                tone_text(row.tone),
                false,
            ));
        }
        grid = grid.child(card_divider()).child(line);
    }
    grid.into_element()
}

fn progress_bar(progress: &ProgressBar) -> AnyElement {
    let fraction = progress.fraction();
    let amount = progress.detail.clone().unwrap_or_else(|| match fraction {
        Some(fraction) => format!("{}%", (fraction * 100.0).round() as u32),
        None => "In progress".to_owned(),
    });
    let fill = match progress.tone {
        Tone::Error => palette::destructive_text(),
        Tone::Warning => palette::warning_icon(),
        Tone::Success => palette::provider_dot_green(),
        _ => palette::nav_active_bg(),
    };
    view()
        .accessible(true)
        .role(AccessibilityRole::Progressbar)
        .label(format!("{}, {amount}", progress.label))
        .gap(px(5.0))
        // The label takes the room the amount leaves it and wraps there; the amount keeps to its
        // share of the row, wrapping past it.
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    text(progress.label.clone())
                        .shrink_and_wrap()
                        .flex_1()
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(amount)
                        .shrink_and_wrap()
                        .max_w(relative(AMOUNT_MAX_SHARE))
                        .text_right()
                        .text_size(px(11.5))
                        .tabular_nums()
                        .text_color(palette::text_muted()),
                ),
        )
        .child(
            view()
                .h(px(6.0))
                .w_full()
                .rounded_full()
                .bg(palette::subtle_surface_bg())
                .overflow_hidden()
                .child(
                    view()
                        .h_full()
                        .rounded_full()
                        .w(relative(fraction.unwrap_or(0.35) as f32))
                        .bg(fill)
                        .opacity(if fraction.is_some() { 1.0 } else { 0.55 }),
                ),
        )
        .into_element()
}

fn badge_pill(badge: &Badge) -> impl IntoElement {
    let (bg, color) = match badge.tone {
        Tone::Success => (palette::status_success_bg(), palette::success_text()),
        Tone::Warning => (palette::pill_warning_bg(), palette::pill_warning_text()),
        Tone::Error => (palette::pill_error_bg(), palette::pill_error_text()),
        Tone::Info => (palette::status_running_bg(), palette::link_blue()),
        _ => (palette::tag_pill_bg(), palette::text_secondary()),
    };
    // A text too long for the row is cut with an ellipsis inside the pill, which shrinks to it.
    view().flex_row().child(
        view()
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .px(px(8.0))
            .py(px(2.0))
            .rounded_full()
            .bg(bg)
            .child(
                text(badge.text.clone())
                    .shrink_and_truncate()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color),
            ),
    )
}

fn callout_box(callout: &Callout) -> AnyElement {
    let (accent, icon) = match callout.tone {
        Tone::Warning => (
            palette::warning_icon(),
            icons::alert_circle(palette::warning_icon()).into_element(),
        ),
        Tone::Error => (
            palette::destructive_text(),
            icons::alert_circle(palette::destructive_text()).into_element(),
        ),
        Tone::Success => (
            palette::provider_dot_green(),
            icons::check(palette::success_text()).into_element(),
        ),
        Tone::Info => (
            palette::banner_info_border(),
            icons::info_circle(palette::link_blue()).into_element(),
        ),
        _ => (
            palette::border_color(),
            icons::info_circle(palette::text_secondary()).into_element(),
        ),
    };
    let mut content = view().flex_1().min_w(px(0.0)).gap(px(3.0)).child(
        text(callout.title.clone())
            .text_size(px(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_primary()),
    );
    if !callout.body.is_empty() {
        content = content.child(
            text(callout.body.clone())
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        );
    }
    view()
        .accessible(true)
        .label(if callout.body.is_empty() {
            callout.title.clone()
        } else {
            format!("{}. {}", callout.title, callout.body)
        })
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .p(px(11.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(accent)
        .bg(palette::card_inset_bg())
        .child(icon)
        .child(content)
        .into_element()
}

fn markdown_node(markdown: &Markdown) -> AnyElement {
    untrusted_markdown(markdown.markdown.clone()).into_element()
}

/// Code with each of its lines whole: a line wider than the block, such as one with a hash, a URL
/// or a token that has no place to break, scrolls sideways rather than being cut off.
fn code_block(code: &CodeBlock) -> AnyElement {
    view()
        .rounded(px(8.0))
        .bg(palette::card_inset_bg())
        .border_1()
        .border_color(palette::border_color())
        .overflow_hidden()
        .child(mono_block(
            view().px(px(10.0)).py(px(8.0)).child(
                text(code.code.clone())
                    .text_size(px(12.0))
                    .text_color(palette::text_primary()),
            ),
        ))
        .into_element()
}
