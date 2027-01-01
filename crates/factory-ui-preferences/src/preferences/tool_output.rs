use super::*;
use nsh_core::{RevealOptions, ScrollAlignment};
use store::tool_output::{CleanupPreview, preview_cleanup, refresh, revision, take_cleanup_focus};

pub(super) fn card() -> impl IntoElement {
    let preview = signal_with(None, SignalEquals::Never);
    let busy = signal(false);
    let message = signal(None::<String>);
    effect(move || {
        let rev = revision();
        preview.set(None);
        spawn(async move {
            let result = preview_cleanup().await;
            if rev == revision() {
                preview.set(Some(result));
            }
        });
    });
    grouped_card("Stored tool output")
        .test_id("prefs-tool-output")
        .child(card_divider())
        .child(dynamic(move || {
            let result = preview.get();
            let summary = match result {
                Some(Ok(seen)) => return details(seen, busy, message),
                Some(Err(reason)) => reason,
                None => {
                    return text("Checking stored output…")
                        .px(px(16.))
                        .pb(px(10.))
                        .into_element();
                }
            };
            setting_row(
                "Local storage",
                summary,
                focus_target(secondary_button("Refresh", refresh)),
            )
            .into_element()
        }))
        .child(dynamic(move || {
            message.get().map(|m| {
                text(m)
                    .selectable(true)
                    .px(px(16.))
                    .pb(px(10.))
                    .text_size(px(12.))
                    .text_color(palette::text_secondary())
            })
        }))
}

fn focus_target(button: nsh_base::ButtonElement) -> nsh_base::ButtonElement {
    let target = element_ref();
    button
        .element_ref(&target)
        .on_layout(move |_: &Bounds<Points>| {
            if take_cleanup_focus() {
                target.focus();
                target.reveal(
                    RevealOptions::default()
                        .vertical(ScrollAlignment::Nearest)
                        .animated(false),
                );
            }
        })
}

fn details(
    seen: CleanupPreview,
    busy: Signal<bool>,
    message: Signal<Option<String>>,
) -> AnyElement {
    let usage = &seen.usage;
    let count = usage.affected.len();
    let refresh_button = secondary_button_id("prefs-output-refresh", "Refresh", refresh);
    let mut content = view().child(setting_row(
        "Full results and edits",
        format!(
            "{} bytes stored. Running, paused, held and interrupted runs keep their output.",
            usage.bytes
        ),
        if count == 0 {
            focus_target(refresh_button)
        } else {
            refresh_button
        },
    ));
    if count != 0 {
        let mut list = view().gap(px(4.));
        for run in &usage.affected {
            list = list.child(
                text(format!(
                    "{} #{} · {} · {} bytes",
                    run.project, run.number, run.workflow, run.bytes
                ))
                .selectable(true)
                .text_size(px(12.))
                .text_color(palette::text_secondary()),
            );
        }
        let summary = format!(
            "{count} run{} · {} bytes to free",
            if count == 1 { "" } else { "s" },
            usage.savings()
        );
        content=content.child(card_divider()).child(setting_row(
            "Completed, failed and stopped runs",
            summary.clone(),
            focus_target(secondary_button_id("prefs-output-clean","Clean up…",move||{
                let seen=seen.clone();
                confirm_destructive(
                    "Remove full tool results and edits?",
                    format!("{summary}. This can’t be undone. Run history, previews, final diffs, reviews, local artifacts and Retry Step stay."),
                    "Remove Output",
                    move||{
                        busy.set(true);
                        message.set(None);
                        seen.clean(move|result|{
                            busy.set(false);
                            message.set(Some(match result {
                                Ok(bytes)=>format!("Freed {bytes} bytes of stored output."),
                                Err(reason)=>reason.to_owned(),
                            }));
                        });
                    }
                );
            }).disabled(move||busy.get())),
        )).child(scroll().max_h(px(150.)).mx(px(16.)).mb(px(12.)).child(list));
    }
    content.into_element()
}
