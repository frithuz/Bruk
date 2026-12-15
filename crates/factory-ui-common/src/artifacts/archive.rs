//! The same version and recipient actions in a run and in Settings. Poll
//! local progress while mounted, without reloading previews or review gates.
use super::{detail, palette, problem, secondary_button};
use crate::settings_form::action_button;
use factory_store::artifacts::access::status::{Action, Selection, Status};
use nsh_core::prelude::*;
use std::{sync::Arc, time::Duration};

type Request = Signal<Option<(Status, bool)>>;

pub fn archive(selection: Selection, prefix: &'static str) -> impl IntoElement {
    let loaded = signal(None);
    let refresh = signal(0u32);
    let message = signal("");
    let request: Request = signal(None);
    let reload = move || refresh.update(|n| *n = n.wrapping_add(1));
    effect(move || {
        let revision = refresh.get();
        let selection = selection.clone();
        spawn(async move {
            loop {
                let result = selection.clone().load().await;
                if revision != refresh.get_untracked() {
                    return;
                }
                let pending = result
                    .as_ref()
                    .is_ok_and(|rows| rows.iter().any(|s| s.action == Some(Action::Cancel)));
                loaded.set(Some(result.map(Arc::new)));
                timer(Duration::from_secs(if pending { 2 } else { 15 })).await;
            }
        });
    });
    // Own the task here. An acknowledgement can replace the row that
    // started it before the action has returned to the window.
    effect(move || {
        let Some((status, confirmed)) = request.get() else {
            return;
        };
        message.set("Checking delivery…");
        spawn(async move {
            let result = status.perform(confirmed).await;
            message.set(result.unwrap_or_else(|error| error));
            request.set(None);
            reload();
        });
    });
    view()
        .test_id(&format!("{prefix}-archive"))
        .min_w(px(0.))
        .gap(px(8.))
        .child(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    text("Archive delivery")
                        .role(AccessibilityRole::Header)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary())
                        .text_size(px(13.)),
                )
                .child(
                    secondary_button("Refresh".into(), reload)
                        .test_id(&format!("{prefix}-archive-refresh"))
                        .accessibility_label("Refresh archive delivery status"),
                ),
        )
        .child(dynamic(move || {
            let message = message.get();
            (!message.is_empty()).then(|| {
                text(message)
                    .accessibility_live_region(|| nsh_core::LiveRegion::Polite)
                    .text_size(px(12.))
                    .text_color(palette::text_primary())
            })
        }))
        .child(dynamic(move || match loaded.get() {
            None => detail("Reading archive status…").into_element(),
            Some(Err(error)) => problem(error).into_element(),
            Some(Ok(rows)) if rows.is_empty() => detail("No workflow files.").into_element(),
            Some(Ok(rows)) => {
                let count = rows.len();
                let render =
                    move |i: usize| row(rows[i].clone(), format!("{prefix}-archive-{i}"), request);
                if count <= 3 {
                    let mut list = view().gap(px(10.));
                    for i in 0..count {
                        list = list.child(render(i));
                    }
                    list.into_element()
                } else {
                    view()
                        .h(px(300.))
                        .child(super::export::pages(count, render))
                        .into_element()
                }
            }
        }))
}

fn row(status: Status, id: String, request: Request) -> AnyElement {
    let body = view()
        .min_w(px(0.))
        .gap(px(5.))
        .child(
            text(status.label.clone())
                .test_id(&id)
                .accessibility_live_region(|| nsh_core::LiveRegion::Polite)
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
        .child(detail(status.hint));
    let Some(action) = status.action else {
        return body.into_element();
    };
    let (caption, suffix) = match action {
        Action::Cancel => ("Cancel delivery", "cancel"),
        Action::Retry => ("Retry", "retry"),
        Action::Review => ("Review retry…", "review"),
    };
    let reviewing = signal(false);
    let busy = move || request.with(Option::is_some);
    let first = status.clone();
    body.child(view().flex_row().child(
        secondary_button(caption.into(), move || {
            if action == Action::Review {
                reviewing.set(true);
            } else {
                request.set(Some((first.clone(), false)));
            }
        }).test_id(&format!("{id}-{suffix}"))
        .disabled(move || busy() || reviewing.get())
        .accessibility_label(format!("{caption} · {}", status.label))
    ))
    .child(when(move || reviewing.get(), move || {
        let selected = status.clone();
        view().gap(px(6.))
            .child(text("Check the destination first. Some or all of this version may already be there. Sending it again could create a duplicate.")
                .role(AccessibilityRole::Alert)
                .accessibility_live_region(|| nsh_core::LiveRegion::Assertive)
                .text_size(px(12.)).text_color(palette::destructive_text()))
            .child(view().flex_row().flex_wrap().gap(px(8.))
                .child(secondary_button("Go back".into(), move || reviewing.set(false))
                    .test_id(&format!("{id}-back")).disabled(busy))
                .child(action_button("Send again".into(), true, move || {
                    request.set(Some((selected.clone(), true)));
                    reviewing.set(false);
                })
                .test_id(&format!("{id}-repeat")).disabled(busy)
                .accessibility_label(format!("Send again despite possible duplication · {}", status.label))))
    })).into_element()
}
