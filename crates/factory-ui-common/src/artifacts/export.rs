use super::{File, detail, palette, preview, problem, secondary_button, wrapping_mono_block};
use crate::{
    controls::{checkbox, form_sheet},
    settings_form::primary_button,
};
use factory_store::artifacts::export::{Catalog, Choice, Item, Preview};
use nsh_core::prelude::*;
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

type Cancel = Signal<Option<Arc<AtomicBool>>>;

pub(super) fn button(file: File, prefix: &str) -> impl IntoElement {
    let open = signal(false);
    let writing: Cancel = signal_with(None, SignalEquals::Never);
    let close = move || {
        writing.with_untracked(|token| {
            if let Some(cancel) = token {
                cancel.store(true, Ordering::Release);
            } else {
                open.set(false);
            }
        });
    };
    view()
        .flex_row()
        .child(
            secondary_button("Export versions…".into(), move || open.set(true))
                .test_id(&format!("{prefix}-artifact-export")),
        )
        .child(
            form_sheet("Export workflow files", move || open.get(), close).child(
                view()
                    .flex_1()
                    .min_h(px(0.))
                    .gap(px(12.))
                    .p(px(20.))
                    .child(
                        text("Export workflow files")
                            .text_size(px(17.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_primary()),
                    )
                    .child(dynamic(move || {
                        open.get().then(|| load(file.clone(), writing))
                    }))
                    .child(
                        secondary_button("Cancel".into(), close).test_id("artifact-export-cancel"),
                    ),
            ),
        )
}

fn load(file: File, writing: Cancel) -> AnyElement {
    let loaded = signal_with(None, SignalEquals::Never);
    spawn(async move {
        loaded.set(Some(file.catalog().await));
    });
    dynamic(move || match loaded.get() {
        None => detail("Loading versions…").into_element(),
        Some(Err(e)) => problem(e).into_element(),
        Some(Ok(catalog)) => select(catalog, writing),
    })
}

fn select(catalog: Arc<Catalog>, writing: Cancel) -> AnyElement {
    let selected = signal(BTreeSet::<usize>::new());
    let contents = signal(false);
    let confirm = signal(false);
    view()
        .flex_1()
        .min_h(px(0.))
        .gap(px(10.))
        .child(detail(format!(
            "{} · Current run first, then other runs in this project",
            catalog.project
        )))
        .child(dynamic(move || {
            if confirm.get() {
                return review(
                    catalog.clone(),
                    selected.get_untracked(),
                    contents.get_untracked(),
                    confirm,
                    writing,
                );
            }
            let rows = catalog.clone();
            view()
                .flex_1()
                .min_h(px(0.))
                .gap(px(10.))
                .child(pages(rows.choices.len(), move |index| {
                    let choice = &rows.choices[index];
                    view()
                        .gap(px(4.))
                        .child(
                            checkbox(
                                move || selected.with(|set| set.contains(&index)),
                                move || {
                                    selected.update(|set| {
                                        if !set.insert(index) {
                                            set.remove(&index);
                                        }
                                    })
                                },
                            )
                            .test_id(&format!("artifact-select-{index}"))
                            .accessibility_label(format!(
                                "Select {} · {}",
                                choice.title,
                                choice.file.version()
                            ))
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(label(choice)),
                        )
                        .child(detail(choice.details()))
                        .child(detail(format!("Version {}", choice.file.version())))
                        .into_element()
                }))
                .child(
                    checkbox(
                        move || contents.get(),
                        move || contents.update(|v| *v = !*v),
                    )
                    .test_id("artifact-export-contents")
                    .accessibility_label("Include original files")
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(detail("Include original files")),
                )
                .child(
                    text(move || {
                        format!(
                            "{} selected · {}",
                            selected.with(BTreeSet::len),
                            if contents.get() {
                                "Inventory and files"
                            } else {
                                "Inventory only"
                            }
                        )
                    })
                    .text_size(px(12.))
                    .text_color(palette::text_secondary()),
                )
                .child(
                    primary_button("Preview package".into(), move || confirm.set(true))
                        .test_id("artifact-export-preview")
                        .disabled(move || selected.with(BTreeSet::is_empty)),
                )
                .into_element()
        }))
        .into_element()
}

fn label(choice: &Choice) -> impl IntoElement {
    text(choice.title.clone())
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette::text_primary())
}

pub(super) fn pages(count: usize, row: impl Fn(usize) -> AnyElement + 'static) -> impl IntoElement {
    const PAGE: usize = 20;
    let page = signal(0usize);
    let mut body = view().flex_1().min_h(px(0.)).gap(px(6.));
    if count > PAGE {
        let total = count.div_ceil(PAGE);
        body = body.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    secondary_button("Previous".into(), move || {
                        page.update(|n| *n = n.saturating_sub(1))
                    })
                    .disabled(move || page.get() == 0),
                )
                .child(
                    text(move || format!("{} of {total}", page.get() + 1))
                        .text_size(px(12.))
                        .text_color(palette::text_secondary()),
                )
                .child(
                    secondary_button("Next".into(), move || page.update(|n| *n += 1))
                        .disabled(move || page.get() + 1 >= total),
                ),
        );
    }
    body.child(dynamic(move || {
        let start = page.get() * PAGE;
        let mut list = view().gap(px(14.)).min_w(px(0.));
        for index in start..(start + PAGE).min(count) {
            list = list.child(row(index));
        }
        scroll().flex_1().min_h(px(0.)).child(list)
    }))
}

fn review(
    catalog: Arc<Catalog>,
    selected: BTreeSet<usize>,
    contents: bool,
    confirm: Signal<bool>,
    writing: Cancel,
) -> AnyElement {
    let checked = signal_with(None, SignalEquals::Never);
    spawn(async move {
        checked.set(Some(catalog.preview(selected, contents).await));
    });
    view()
        .flex_1()
        .min_h(px(0.))
        .gap(px(10.))
        .child(dynamic(move || match checked.get() {
            None => detail("Verifying selected versions…").into_element(),
            Some(Err(e)) => problem(e).into_element(),
            Some(Ok(plan)) => summary(plan, writing),
        }))
        .child(
            secondary_button("Change selection".into(), move || confirm.set(false))
                .test_id("artifact-export-back")
                .disabled(move || writing.with(Option::is_some)),
        )
        .into_element()
}

fn preview_row(item: &Item, index: usize) -> AnyElement {
    let choice = &item.choice;
    let record = signal(false);
    let json = item.manifest();
    let mut body = view()
        .gap(px(4.))
        .child(label(choice))
        .child(detail(choice.details()))
        .child(detail(item.summary()))
        .child(detail(format!("SHA-256 {}", choice.file.digest())))
        .child(
            secondary_button("Manifest record".into(), move || {
                record.update(|v| *v = !*v)
            })
            .test_id(&format!("artifact-export-record-{index}"))
            .accessibility_label(format!("Manifest record for {}", choice.title))
            .expanded(move || Some(record.get())),
        )
        .child(dynamic(move || {
            record.get().then(|| {
                let body = text(json.clone())
                    .text_size(px(12.))
                    .text_color(palette::text_primary());
                wrapping_mono_block(0., [body])
            })
        }));
    if item.can_preview() {
        let expanded = signal(false);
        let file = choice.file.clone();
        body = body
            .child(
                secondary_button("Preview text".into(), move || expanded.update(|v| *v = !*v))
                    .test_id(&format!("artifact-export-text-{index}"))
                    .accessibility_label(format!("Preview {}", choice.title))
                    .expanded(move || Some(expanded.get())),
            )
            .child(dynamic(move || {
                expanded.get().then(|| preview(file.clone(), false))
            }));
    }
    body.into_element()
}

fn summary(plan: Arc<Preview>, writing: Cancel) -> AnyElement {
    let rows = plan.clone();
    let message = signal(None);
    let save = primary_button("Choose folder…".into(), move || {
        let cancel = Arc::new(AtomicBool::new(false));
        writing.set(Some(cancel.clone()));
        message.set(Some("Preparing export…".to_owned()));
        plan.clone().choose_folder(cancel, move |result| {
            writing.set(None);
            message.set(Some(result.unwrap_or_else(str::to_owned)));
        });
    })
    .test_id("artifact-export-save")
    .disabled(move || writing.with(Option::is_some));
    view()
        .flex_1()
        .min_h(px(0.))
        .gap(px(10.))
        .child(detail(rows.summary()))
        .child(detail("IDs and checksums can link versions across packages. Local names stay here."))
        .child(detail("Bruk skips known credential matches. Review original files for other sensitive information before sharing."))
        .child(pages(rows.items.len(), move |index| preview_row(&rows.items[index], index)))
        .child(dynamic(move || message.get().map(detail)))
        .child(save)
        .into_element()
}
