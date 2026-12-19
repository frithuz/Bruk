//! The same local status, receiver status and file preview follow a run
//! in the workspace inspector and in its full view.
use crate::{
    controls::form_sheet,
    settings_form::{primary_button, secondary_button},
};
use factory_store::audit::{self, Preview, Status};
use factory_ui_kit::{long_text::wrapping_mono_block, palette};
use factory_workflows::RunExecutionState;
use nsh_core::prelude::*;

pub fn panel(
    selected: impl Fn() -> Option<String> + 'static,
    phase: impl Fn() -> Option<RunExecutionState> + 'static,
) -> impl IntoElement {
    let id = computed(move || {
        if factory_store::demo_mode() {
            None
        } else {
            selected()
        }
    });
    let phase = computed(phase);
    dynamic(move || id.get().map(|id| run(id, phase)))
}

fn run(id: String, phase: Memo<Option<RunExecutionState>>) -> impl IntoElement {
    let status = signal(None::<Status>);
    let refresh = signal(0_u32);
    let open = signal(false);
    let selected = id.clone();
    // Keep delivery health current after the workflow stops. The UI owner
    // cancels this task when the run is no longer in view.
    effect(move || {
        refresh.get();
        phase.get();
        let id = selected.clone();
        spawn(async move {
            loop {
                let next = audit::status(id.clone()).await;
                status.set(Some(next));
                timer(std::time::Duration::from_secs(15)).await;
            }
        });
    });
    let preview = signal_with(None::<Result<Preview, ()>>, SignalEquals::Never);
    let selected = id.clone();
    effect(move || {
        if open.get() {
            let id = selected.clone();
            spawn(async move {
                preview.set(Some(audit::preview(id).await.ok_or(())));
            });
        }
    });
    let close = move || {
        batch(|| {
            open.set(false);
            preview.set(None);
        });
    };
    view()
        .test_id("audit-panel")
        .gap(px(6.))
        .p(px(12.))
        .rounded(px(8.))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .child(
            view().flex_row().items_center().flex_wrap().gap(px(8.))
                .child(text("Audit evidence").text_size(px(13.)).font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()))
                .child(secondary_button("Refresh".into(), move || refresh.update(|n| *n = n.wrapping_add(1)))
                    .test_id("audit-refresh"))
                .child(secondary_button("Export Audit Evidence…".into(), move || open.set(true))
                    .test_id("audit-export")
                    .disabled(move || !status.with(|s| s.as_ref().is_some_and(|s| s.available)))),
        )
        .child(text(format!("Run {id}"))
            .test_id("audit-run").text_size(px(11.)).text_color(palette::text_muted()))
        .child(text(move || status.with(|s| s.as_ref().map_or_else(
            || "Reading local evidence…".to_owned(), |s| s.local.clone())))
            .test_id("audit-local").text_size(px(12.))
            .text_color(move || if status.with(|s| s.as_ref().is_some_and(|s| s.problem)) {
                palette::destructive_text()
            } else { palette::text_secondary() }))
        .child(text(move || status.with(|s| s.as_ref().map(|s| s.delivery.clone()).unwrap_or_default()))
            .test_id("audit-delivery").text_size(px(12.)).text_color(palette::text_secondary()))
        .child(
            form_sheet("Export Audit Evidence", move || open.get(), close).child(
                view().flex_1().min_h(px(0.)).gap(px(12.)).p(px(20.))
                    .child(text("Export Audit Evidence").text_size(px(17.)).font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()))
                    .child(text(format!("Run {id}")).text_size(px(12.)).text_color(palette::text_secondary()))
                    .child(text("Review the JSON before sharing. Account references, repository details and file digests may identify people or work. Choose a new .json file.")
                        .text_size(px(12.5)).text_color(palette::text_secondary()))
                    .child(dynamic(move || match preview.get() {
                        None => text("Preparing snapshot…").into_element(),
                        Some(Err(())) => text("Cannot prepare the file. Check local storage and the signing key, then try again.")
                            .test_id("audit-preview-error").text_color(palette::destructive_text()).into_element(),
                        Some(Ok(file)) => preview_body(file, close).into_element(),
                    }))
                    .child(secondary_button("Cancel".into(), close).test_id("audit-cancel")),
            )
        )
}

/// Render one page at a time. Large runs can contain many signed events.
fn preview_body(file: Preview, close: impl Fn() + 'static) -> impl IntoElement {
    let page = signal(0_usize);
    let count = file.pages();
    let size = file.len_bytes();
    let save = file.clone();
    view()
        .flex_1()
        .min_h(px(0.))
        .gap(px(10.))
        .child(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    secondary_button("Previous".into(), move || {
                        page.update(|n| *n = n.saturating_sub(1))
                    })
                    .disabled(move || page.get() == 0),
                )
                .child(
                    text(move || format!("{} of {count} · {size} bytes", page.get() + 1))
                        .text_size(px(12.))
                        .text_color(palette::text_secondary()),
                )
                .child(
                    secondary_button("Next".into(), move || page.update(|n| *n += 1))
                        .disabled(move || page.get() + 1 >= count),
                ),
        )
        .child(dynamic(move || {
            let body = text(file.page(page.get()).to_owned())
                .test_id("audit-preview")
                .text_size(px(11.))
                .text_color(palette::text_primary());
            scroll()
                .flex_1()
                .min_h(px(0.))
                .bg(palette::card_inset_bg())
                .child(wrapping_mono_block(0., [body]))
        }))
        .child(
            primary_button("Save JSON…".into(), move || {
                close();
                save.clone().choose_file();
            })
            .test_id("audit-save"),
        )
}
