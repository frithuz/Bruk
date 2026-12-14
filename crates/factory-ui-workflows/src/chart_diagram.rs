//! One card per authored state, in a scrollable containment tree. Transition
//! destinations are navigable links. A cycle can never expand another card.

use factory_ui_common::controls::button;
use factory_ui_kit::{long_text::TextInRow, palette};
use factory_workflows::{NodePath, chart::diagram::Diagram};
use nsh_core::{
    element::{KeyOptions, on_key_with},
    keymap::When,
    prelude::*,
};
use std::collections::BTreeMap;

fn name(path: &NodePath) -> String {
    if path.is_empty() {
        "Workflow".into()
    } else {
        path.to_string()
    }
}

/// `badges` holds validation problems in the editor, or visit status when
/// drawing a frozen run. Only the editor supplies a layout callback.
pub fn canvas(
    prefix: &'static str,
    diagram: &Diagram,
    selected: &NodePath,
    select: impl Fn(NodePath) + Clone + 'static,
    badges: &BTreeMap<NodePath, String>,
    move_card: Option<fn(NodePath, bool)>,
) -> AnyElement {
    let viewport = element_ref();
    let content = element_ref();
    let positions = diagram
        .cards
        .iter()
        .enumerate()
        .map(|(i, c)| (&c.path, i))
        .collect::<BTreeMap<_, _>>();
    for (key, delta) in [("up", -1), ("down", 1)] {
        if let Some(path) = diagram.relative(selected, delta).cloned() {
            let callback = select.clone();
            on_key_with(
                key,
                KeyOptions {
                    when: When::NotEditing,
                    ..Default::default()
                },
                move |_| callback(path.clone()),
            );
        }
    }
    let mut body = view().element_ref(&content).gap(px(10.)).p(px(16.));
    for (i, card) in diagram.cards.iter().enumerate() {
        let path = card.path.clone();
        let chosen = path == *selected;
        let id = format!("{prefix}-state-{}", name(&path));
        let mut kind = card.kind.clone();
        if card.lane {
            kind = format!("Lane · {kind}");
        }
        if card.entry {
            kind = format!("Initial · {kind}");
        }
        let click = select.clone();
        let target = path.clone();
        let mut heading = view().flex_row().items_center().gap(px(6.)).child(
            button()
                .test_id(&id)
                .accessibility_label(name(&path))
                .on_press(move || click(target.clone()))
                .flex_1()
                .min_w(px(0.))
                .items_start()
                .gap(px(4.))
                .child(
                    text(kind)
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if card.kind == "Final" {
                            palette::success_text()
                        } else {
                            palette::text_secondary()
                        }),
                )
                .child(
                    text(card.title.clone())
                        .shrink_and_wrap()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(14.))
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(name(&path))
                        .shrink_and_truncate_middle()
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        );
        if let Some(move_card) = move_card.filter(|_| !path.is_empty()) {
            for (up, symbol, action) in [(true, "↑", "up"), (false, "↓", "down")] {
                let target = path.clone();
                heading = heading.child(
                    button()
                        .test_id(&format!("{id}-{action}"))
                        .accessibility_label(format!("Move {} {action} on canvas", name(&target)))
                        .on_press(move || move_card(target.clone(), up))
                        .p(px(6.))
                        .rounded(px(5.))
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(
                            text(symbol)
                                .text_size(px(15.))
                                .text_color(palette::text_secondary()),
                        ),
                );
            }
        }
        let depth = path.ids().len().saturating_sub(1).min(6);
        let mut panel = view()
            .ml(px(depth as f32 * 16.))
            .gap(px(6.))
            .p(px(12.))
            .rounded(px(10.))
            .border_1()
            .border_color(if chosen {
                palette::card_selected_border()
            } else {
                palette::border_color()
            })
            .bg(if chosen {
                palette::card_selected_bg()
            } else {
                palette::card_bg()
            })
            .child(heading);
        if chosen {
            let anchor = element_ref();
            panel = panel
                .element_ref(&anchor)
                .test_id(&format!("{prefix}-selected"))
                // All three refs need their mounted geometry before a
                // keyboard or route selection can reveal the new card.
                .on_layout(move |_: &Bounds<Points>| reveal(viewport, content, anchor));
        }
        if let Some(message) = badges.get(&path) {
            panel = panel.child(
                view().test_id(&format!("{id}-badge")).child(
                    text(message.clone())
                        .text_size(px(12.))
                        .text_color(palette::warning_text()),
                ),
            );
        }
        for call in &card.invocations {
            panel = panel.child(
                text(format!("{}  ·  {}", call.id, call.src))
                    .shrink_and_truncate_middle()
                    .text_size(px(12.))
                    .text_color(palette::text_secondary()),
            );
        }
        for (j, edge) in card.edges.iter().enumerate() {
            let trigger = edge.invoke_id.as_ref().map_or_else(
                || edge.trigger.clone(),
                |id| format!("{id} · {}", edge.trigger),
            );
            let color = match edge.trigger.as_str() {
                "onError" | "onTimeout" => palette::destructive_text(),
                "onDone" => palette::success_text(),
                _ => palette::text_primary(),
            };
            let mut route = view()
                .test_id(&format!("{id}-edge-{j}"))
                .gap(px(3.))
                .p(px(7.))
                .rounded(px(5.))
                .bg(palette::card_inset_bg())
                .child(
                    text(trigger)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(12.))
                        .text_color(color),
                );
            if let Some(guard) = &edge.guard {
                route = route.child(
                    text(format!("If {guard}"))
                        .shrink_and_wrap()
                        .text_size(px(12.))
                        .text_color(palette::text_secondary()),
                );
            }
            for target in &edge.targets {
                let click = select.clone();
                let destination = target.clone();
                let symbol = if target == &path {
                    "↻"
                } else if positions.get(target).is_some_and(|index| *index < i) {
                    "↰"
                } else {
                    "→"
                };
                route = route.child(
                    button()
                        .accessibility_label(format!("Go to {}", name(target)))
                        .on_press(move || click(destination.clone()))
                        .items_start()
                        .child(
                            text(format!("{symbol}  {}", name(target)))
                                .shrink_and_truncate_middle()
                                .text_size(px(12.))
                                .text_color(palette::link_blue()),
                        ),
                );
            }
            panel = panel.child(route);
        }
        body = body.child(panel);
    }
    scroll()
        .element_ref(&viewport)
        .test_id(&format!("{prefix}-diagram-scroll"))
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .child(body)
        .into_element()
}

fn reveal(viewport: ElementRef, content: ElementRef, anchor: ElementRef) {
    spawn(async move {
        let (view, body, item) = (viewport.measure(), content.measure(), anchor.measure());
        let (Some(view), Some(body), Some(item)) = (view.await, body.await, item.await) else {
            return;
        };
        if item.page.y < view.page.y
            || item.page.y + item.frame.size.height > view.page.y + view.frame.size.height
        {
            viewport.scroll_to(
                point(px(0.), px(((item.page.y - body.page.y).0 - 12.).max(0.))),
                false,
            );
        }
    });
}
