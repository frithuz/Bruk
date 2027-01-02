use super::*;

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
    snapshot = snapshot.child(inspector::body(label).test_id("rp-change-totals"));
    if change.coverage == Coverage::Partial {
        snapshot = snapshot.child(inspector::body("Some changes couldn’t be read."));
    }
    for (i, part) in change.parts.iter().enumerate() {
        let key = format!("{:?}/{:?}", change.lane, part.path);
        snapshot = snapshot.child(section(ctx, &key, i + 1, part, live));
    }
    snapshot
}

fn section(ctx: Context, key: &str, number: usize, part: &Part, live: &[DiffFileChange]) -> View {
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
    for item in &part.files {
        body = body.child(file(item, live));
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

fn file(item: &Item, live: &[DiffFileChange]) -> View {
    let f = &item.recorded.file;
    let mut body = view()
        .min_w(px(0.))
        .test_id("rp-change-file")
        .border_t_1()
        .border_color(palette::divider_color());
    let path = f.renamed_from.as_ref().map_or_else(
        || f.path.clone(),
        |old| format!("Renamed {old} → {}", f.path),
    );
    let mut header = view()
        .gap(px(5.))
        .min_w(px(0.))
        .px(px(14.))
        .py(px(8.))
        .bg(palette::subtle_surface_bg())
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap(px(8.))
                .items_center()
                .justify_between()
                .child(inspector::label(path).app_class("font-mono"))
                .child(inspector::body(if f.binary {
                    "Binary file".into()
                } else {
                    format!("{} added · {} removed", f.additions, f.deletions)
                })),
        );
    if !item.earlier.is_empty() {
        header = header.child(inspector::body(format!(
            "Also changed by {}",
            item.earlier.join(", ")
        )));
    }
    if !item.possible.is_empty() {
        header = header.child(inspector::body(format!(
            "The last change could be from any of these steps · {}",
            item.possible.join(", ")
        )));
    }
    body = body.child(header);
    if !f.complete_patch(item.patch.as_deref().map(Vec::as_slice)) {
        body = body.child(
            inspector::body("The complete patch isn’t available for this version.").p(px(10.)),
        );
        let mut previews = live
            .iter()
            .filter(|p| p.path == f.path && !p.lines.is_empty());
        if let Some(preview) = previews.next()
            && previews.next().is_none()
        {
            body = body
                .child(
                    inspector::body("Working copy preview · Recorded separately and may differ.")
                        .px(px(10.)),
                )
                .child(factory_ui_common::diff::preview(preview));
        }
    } else if let Some(patch) = &item.patch {
        let mut code = String::new();
        for line in patch.iter() {
            let prefix = if line.new.is_none() {
                "−"
            } else if line.old.is_none() {
                "+"
            } else {
                " "
            };
            code.push_str(prefix);
            code.push_str(line.text.trim_end_matches('\n'));
            code.push('\n');
        }
        if !code.is_empty() {
            body = body.child(inspector::body(code).app_class("font-mono").p(px(10.)));
        }
    }
    body
}
