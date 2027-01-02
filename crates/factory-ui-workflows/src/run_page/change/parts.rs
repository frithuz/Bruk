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
            let line = if change.additions == 1 {
                "line"
            } else {
                "lines"
            };
            let suffix = if change.incomplete {
                " · Counts incomplete"
            } else {
                ""
            };
            format!(
                "{} {file} · {} {line} added · {} removed{suffix}",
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
    let marks = change
        .parts
        .iter()
        .map(|p| {
            ctx.gate
                .with(|gate| p.bookmark(gate.as_deref(), change.lane.as_ref()))
        })
        .collect::<Vec<_>>();
    if !marks.is_empty() {
        snapshot = snapshot.child(seen::summary(ctx, marks.clone()));
    }
    // Avoid guessing which patch belongs to a redacted name collision.
    let mut previews = std::collections::BTreeMap::new();
    for p in live.iter().filter(|p| !p.lines.is_empty()) {
        previews
            .entry(&p.path)
            .and_modify(|saved| *saved = None)
            .or_insert(Some(p));
    }
    for (i, (part, mark)) in change.parts.iter().zip(marks).enumerate() {
        let key = format!("{}/{}/{}", mark.context, mark.section, mark.version);
        let (title, open) = seen::header(ctx, &key, i + 1, &part.title, mark);
        let note = ctx
            .gate
            .with(|gate| gate.as_ref().map(|_| notes::Section::at(change, i)));
        let part = part.clone();
        let files = files[i].clone();
        let preview = part
            .files
            .iter()
            .map(|item| {
                previews
                    .get(&item.recorded.file.path)
                    .copied()
                    .flatten()
                    .cloned()
            })
            .collect::<Vec<_>>();
        snapshot = snapshot.child(
            view()
                .test_id("rp-change-part")
                .border_1()
                .border_color(palette::border_color())
                .rounded(px(11.))
                .min_w(px(0.))
                .bg(palette::card_bg())
                .child(title)
                .child(when(
                    move || open.get(),
                    move || {
                        section(ctx, &key, &part, &preview, &files)
                            .child(note.as_ref().map(|s| notes::editor(ctx, s.clone())))
                    },
                )),
        );
    }
    snapshot
}

fn section(
    ctx: Context,
    key: &str,
    part: &Part,
    previews: &[Option<DiffFileChange>],
    files: &[Signal<bool>],
) -> View {
    let mut heading = view().px(px(14.)).gap(px(7.)).min_w(px(0.));
    if part.description.is_some() || !part.commands.is_empty() {
        heading = heading.pb(px(14.));
    }
    if let Some(voice) = &part.description {
        heading = heading.child(message(ctx, key, voice));
    }
    for (entry, command) in &part.commands {
        let entry = entry.clone();
        let anchor = in_view(ctx.key(&format!("command-{entry:?}")).as_str());
        anchor.on_focus_in(move || reveal(anchor));
        heading = heading.child(
            inspector::link(format!("Command · {command}"), move || {
                nav::open(Screen::Activity(Activity::Entry(entry.clone())))
            })
            .test_id("rp-change-command")
            .element_ref(&anchor),
        );
    }
    let mut body = view().min_w(px(0.)).child(heading);
    for ((item, &open), preview) in part.files.iter().zip(files).zip(previews) {
        body = body.child(file(ctx, key, item, preview.clone(), open));
    }
    body
}

fn message(ctx: Context, key: &str, v: &DescriptionBy) -> View {
    let key = format!("words-{key}");
    let open = ctx.expanded(&key);
    // Until the first native text layout, keep expansion available.
    let long = signal(true);
    let multiline = v.message.lines().count() > 3;
    let anchor = in_view(ctx.key(&key).as_str());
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
    let anchor = in_view(ctx.key(&format!("toggle-all-{:?}", change.lane)).as_str());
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

fn file(
    ctx: Context,
    key: &str,
    item: &Item,
    preview: Option<DiffFileChange>,
    open: Signal<bool>,
) -> View {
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
        let anchor = in_view(ctx.key(&format!("{name}-{key}")).as_str());
        anchor.on_focus_in(move || reveal(anchor));
        anchor
    };
    let controls = PatchControls {
        open,
        all: ctx.expanded(&format!("full-{key}")),
        header: anchor("file"),
        more: anchor("more"),
    };
    diff::patch_card(f, item.patch.as_ref(), controls, attribution, preview)
        .test_id("rp-change-file")
}
