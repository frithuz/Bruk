//! One read-only file viewer for the selected step and its Inbox review.
use crate::settings_form::secondary_button;
use factory_store::artifacts::{self, File, Row, Source};
use factory_ui_kit::{long_text::wrapping_mono_block, palette};
use nsh_core::prelude::*;

mod archive;
mod export;
pub use archive::archive;

pub fn panel(source: Source, blocked: Signal<bool>) -> AnyElement {
    let prefix = match &source {
        Source::Gate(_) => "inbox",
        Source::Step { .. } | Source::Visit { .. } => "wf",
    };
    let loaded = signal_with(None, SignalEquals::Never);
    effect(move || {
        let revision = artifacts::revision();
        let selected = source.clone();
        spawn(async move {
            let result = selected.load().await;
            if revision != artifacts::revision() {
                return;
            }
            blocked.set(result.as_ref().map_or(true, |rows| {
                rows.iter().any(|row| row.required && row.status.is_err())
            }));
            loaded.set(Some(result));
        });
    });
    dynamic(move || {
        let rows = loaded.get()?;
        if rows.as_ref().is_ok_and(Vec::is_empty) {
            return None;
        }
        let export = rows
            .as_ref()
            .ok()
            .and_then(|rows| rows.iter().find_map(|row| row.file.clone()))
            .map(|file| export::button(file, prefix));
        let mut body = view()
            .min_w(px(0.))
            .gap(px(10.))
            .p(px(12.))
            .bg(palette::card_bg())
            .border_1()
            .border_color(palette::border_color())
            .rounded(px(8.))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        text("Local files")
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_primary())
                            .text_size(px(13.)),
                    )
                    .child(
                        secondary_button("Refresh".into(), artifacts::refresh)
                            .test_id(&format!("{prefix}-artifact-refresh"))
                            .accessibility_label("Refresh and verify local files"),
                    )
                    .child(export),
            );
        match rows {
            Ok(rows) => {
                let selection = artifacts::access::status::Selection::step(&rows);
                for (index, row) in rows.into_iter().enumerate() {
                    body = body.child(file_row(row, &format!("{prefix}-artifact-{index}")));
                }
                let policy = factory_store::preferences().advanced.artifact_retention;
                body = body.child(detail(if policy.keep_forever {
                    "Keep forever".to_owned()
                } else {
                    format!(
                        "Retention · {} days after run completion, longer if needed for recovery",
                        policy.days
                    )
                }));
                if let Some(selection) = selection {
                    body = body.child(archive(selection, prefix));
                }
            }
            Err(message) => body = body.child(problem(message)),
        }
        Some(body)
    })
}

fn problem(message: &'static str) -> impl IntoElement {
    text(message)
        .text_size(px(12.))
        .text_color(palette::destructive_text())
}

fn detail(message: impl Into<String>) -> impl IntoElement {
    text(message.into())
        .text_size(px(12.))
        .text_color(palette::text_secondary())
}

fn file_row(row: Row, id: &str) -> AnyElement {
    let mut body = view().gap(px(5.)).min_w(px(0.));
    if let Some(review) = row.review {
        body = body.child(detail(review));
    }
    body = body.child(
        text(row.title.clone())
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_primary()),
    );
    if let Some(file) = &row.file {
        body = body
            .child(detail(row.details))
            .child(detail(format!("Version {}", file.version())));
    }
    if let Err(reason) = row.status {
        if let Some(file) = &row.file {
            body = body.child(detail(format!("SHA-256 {}", file.digest())));
        }
        return body.child(problem(reason)).into_element();
    }
    let Some(file) = row.file else {
        return body.into_element();
    };
    let mut actions = view().flex_row().flex_wrap().items_center().gap(px(8.));
    let mode = signal(None::<bool>);
    if file.text() {
        actions = actions.child(
            secondary_button("Preview".into(), move || toggle(mode, false))
                .test_id(&format!("{id}-preview"))
                .accessibility_label(format!("Preview {}", row.title))
                .expanded(move || Some(mode.get() == Some(false))),
        );
        if file.previous().is_some() {
            actions = actions.child(
                secondary_button("Compare with previous".into(), move || toggle(mode, true))
                    .test_id(&format!("{id}-compare"))
                    .accessibility_label(format!("Compare {} with previous version", row.title))
                    .expanded(move || Some(mode.get() == Some(true))),
            );
        }
        body = body.child(detail("Verified"));
    } else {
        body = body.child(detail("Verified · Binary file · No preview"));
    }
    let save = file.clone();
    actions = actions.child(
        secondary_button("Save a copy…".into(), move || save.clone().choose_file())
            .test_id(&format!("{id}-save"))
            .accessibility_label(format!("Save a copy of {}", row.title)),
    );
    body.child(actions)
        .child(detail(format!("SHA-256 {}", file.digest())))
        .child(dynamic(move || {
            mode.get().map(|compare| preview(file.clone(), compare))
        }))
        .into_element()
}

fn toggle(mode: Signal<Option<bool>>, compare: bool) {
    mode.update(|value| *value = (*value != Some(compare)).then_some(compare));
}

fn preview(file: File, compare: bool) -> AnyElement {
    let content = signal(None);
    let title = if compare {
        format!(
            "Changes from {} · − removed · + added",
            file.previous().unwrap_or_default()
        )
    } else {
        "Plain text preview".into()
    };
    spawn(async move { content.set(Some(file.preview(compare).await)) });
    view()
        .gap(px(5.))
        .min_w(px(0.))
        .child(detail(title))
        .child(dynamic(move || match content.get() {
            Some(Ok(value)) => {
                let body = text(value)
                    .text_size(px(12.))
                    .text_color(palette::text_primary());
                scroll()
                    .max_h(px(280.))
                    .bg(palette::card_inset_bg())
                    .child(wrapping_mono_block(0., [body]))
                    .into_element()
            }
            Some(Err(message)) => problem(message).into_element(),
            None => detail("Verifying file…").into_element(),
        }))
        .into_element()
}
