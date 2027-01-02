use super::*;
use factory_ui_common::diff::{self, PatchControls};

pub(super) fn snapshot(ctx: Context, change: &Change, live: &[DiffFileChange]) -> View {
    let mut snapshot = view().min_w(px(0.)).gap(px(14.)).test_id("rp-snapshot");
    if let Some(lane) = &change.lane {
        let prefix = if ctx.gate.get().is_some() {
            "Review in lane"
        } else {
            "Unmerged lane"
        };
        snapshot = snapshot
            .child(inspector::label(format!("{prefix} · {lane}")).role(AccessibilityRole::Header));
    }
    let label = match change.coverage {
        Coverage::Failed => {
            "Bruk couldn’t read the Git changes. File and line totals are unavailable.".into()
        }
        Coverage::Unavailable => "Git changes are unavailable for this checkout.".into(),
        Coverage::Complete if change.files == 0 => "No files changed in this snapshot.".into(),
        _ => {
            let file = if change.files == 1 { "file" } else { "files" };
            let suffix = if change.incomplete {
                " · Counts incomplete"
            } else {
                ""
            };
            format!(
                "{} {file} · {} lines added · {} removed{suffix}",
                change.files, change.additions, change.deletions
            )
        }
    };
    let files = change
        .parts
        .iter()
        .map(|part| {
            part.files
                .iter()
                .map(|item| {
                    let f = &item.recorded.file;
                    let key = format!("file-{:?}-{}", change.lane, f.version);
                    ctx.toggle(&key, !diff::closed_by_default(&f.path))
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut totals = view()
        .flex_row()
        .flex_wrap()
        .gap(px(8.))
        .items_center()
        .justify_between()
        .child(inspector::body(label).test_id("rp-change-totals"));
    if change.files > 0 {
        totals = totals.child(toggle_all(
            ctx,
            change,
            files.iter().flatten().copied().collect(),
        ));
    }
    snapshot = snapshot.child(totals);
    if change.coverage == Coverage::Partial {
        snapshot = snapshot.child(inspector::body("Some changes couldn’t be read."));
    }
    for (i, part) in change.parts.iter().enumerate() {
        let key = format!("{:?}/{:?}", change.lane, part.path);
        snapshot = snapshot.child(section(ctx, &key, i + 1, part, live, &files[i]));
    }
    snapshot
}

fn section(
    ctx: Context,
    key: &str,
    number: usize,
    part: &Part,
    live: &[DiffFileChange],
    files: &[Signal<bool>],
) -> View {
    let mut heading = view().p(px(14.)).gap(px(7.)).min_w(px(0.)).child(
        text(format!("{number}. {}", part.title))
            .test_id("rp-change-title")
            .role(AccessibilityRole::Header)
            .text_size(px(17.))
            .text_color(palette::text_primary())
            .font_weight(FontWeight::SEMIBOLD)
            .shrink_and_wrap(),
    );
    if let Some(voice) = &part.description {
        heading = heading.child(message(ctx, key, voice));
    }
    for (entry, command) in &part.commands {
        let entry = entry.clone();
        let anchor = focus(ctx.key(&format!("command-{entry:?}")).as_str());
        anchor.on_focus_in(move || reveal(anchor));
        heading = heading.child(
            inspector::link(format!("Command · {command}"), move || {
                nav::open(Screen::Activity(Activity::Entry(entry.clone())))
            })
            .test_id("rp-change-command")
            .element_ref(&anchor),
        );
    }
    let mut body = view()
        .test_id("rp-change-part")
        .border_1()
        .border_color(palette::border_color())
        .rounded(px(11.))
        .min_w(px(0.))
        .bg(palette::card_bg())
        .child(heading);
    for (item, &open) in part.files.iter().zip(files) {
        body = body.child(file(ctx, key, item, live, open));
    }
    body
}

fn message(ctx: Context, key: &str, v: &DescriptionBy) -> View {
    let key = format!("words-{key}");
    let open = ctx.expanded(&key);
    // Until the first native text layout, keep expansion available.
    let long = signal(true);
    let multiline = v.message.lines().count() > 3;
    let anchor = focus(ctx.key(&key).as_str());
    anchor.on_focus_in(move || reveal(anchor));
    let label = move || if open.get() { "Show less" } else { "Read all" };
    view()
        .gap(px(6.))
        .min_w(px(0.))
        .child(inspector::body(format!("Described by {}", v.agent)))
        .child(
            text(v.message.clone())
                .test_id("rp-description")
                .text_color(palette::text_primary())
                .text_size(px(14.))
                .shrink_and_wrap()
                .number_of_lines(move || if open.get() { 0u32 } else { 3 })
                .on_layout(move |bounds: &Bounds<Points>| {
                    let height = bounds.size.height.0;
                    if !open.get_untracked() && height > 0. {
                        long.set(multiline || height >= 3. * 14.);
                    }
                }),
        )
        .child(when(
            move || long.get() || open.get(),
            move || {
                button()
                    .test_id("rp-read-all")
                    .element_ref(&anchor)
                    .self_start()
                    .accessibility_label(move || Some(SharedString::from(label())))
                    .expanded(move || Some(open.get()))
                    .on_press(move || open.update(|v| *v = !*v))
                    .p(px(4.))
                    .rounded(px(5.))
                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                    .child(
                        text(label)
                            .underline()
                            .text_size(px(14.))
                            .text_color(palette::accent_text()),
                    )
            },
        ))
}

fn toggle_all(ctx: Context, change: &Change, files: Vec<Signal<bool>>) -> impl IntoElement + use<> {
    let files = stored(files);
    let closed = computed(move || files.with(|fs| fs.iter().all(|f| !f.get())));
    let label = move || {
        if closed.get() {
            "Expand all"
        } else {
            "Collapse all"
        }
    };
    let anchor = focus(ctx.key(&format!("toggle-all-{:?}", change.lane)).as_str());
    anchor.on_focus_in(move || reveal(anchor));
    button()
        .test_id("rp-toggle-files")
        .element_ref(&anchor)
        .accessibility_label(move || Some(SharedString::from(format!("{} files", label()))))
        .on_press(move || {
            let show = closed.get_untracked();
            files.with(|fs| {
                for f in fs {
                    f.set(show);
                }
            });
        })
        .rounded(px(5.))
        .px(px(6.))
        .py(px(4.))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(label)
                .text_size(px(13.))
                .text_color(palette::accent_text()),
        )
}

fn file(ctx: Context, key: &str, item: &Item, live: &[DiffFileChange], open: Signal<bool>) -> View {
    let f = &item.recorded.file;
    let mut attribution = view().min_w(px(0.)).gap(px(4.)).px(px(14.));
    if !item.earlier.is_empty() {
        attribution = attribution.py(px(6.)).child(inspector::body(format!(
            "Also changed by {}",
            item.earlier.join(", ")
        )));
    }
    if !item.possible.is_empty() {
        attribution = attribution.py(px(6.)).child(inspector::body(format!(
            "The last change could be from any of these steps · {}",
            item.possible.join(", ")
        )));
    }
    let key = format!("{key}-{}", f.version);
    let anchor = |name| {
        let anchor = focus(ctx.key(&format!("{name}-{key}")).as_str());
        anchor.on_focus_in(move || reveal(anchor));
        anchor
    };
    let controls = PatchControls {
        open,
        all: ctx.expanded(&format!("full-{key}")),
        header: anchor("file"),
        more: anchor("more"),
    };
    let mut previews = live
        .iter()
        .filter(|p| p.path == f.path && !p.lines.is_empty());
    let preview = previews
        .next()
        .filter(|_| previews.next().is_none())
        .cloned();
    diff::patch_card(f, item.patch.as_ref(), controls, attribution, preview)
        .test_id("rp-change-file")
}
