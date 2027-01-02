//! A retained patch already has coordinates. Never reconstruct the
//! old/new files from a preview or re-run a diff on redacted text.
use super::*;
use factory_ui_kit::long_text::mono_block;
use factory_workflows::changes::{File, Line, Patch};
use nsh_core::element::{KeyOptions, on_key_with};

const LIMIT: usize = 15;

/// Exact basenames for package locks, plus conventional generated
/// suffixes. Do not fold ordinary source based on size or directory.
pub fn closed_by_default(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or_default();
    matches!(
        name,
        "Cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "go.sum"
            | "uv.lock"
            | "Gemfile.lock"
    ) || [
        ".generated.ts",
        ".generated.js",
        ".pb.go",
        ".min.js",
        ".min.css",
    ]
    .iter()
    .any(|suffix| name.ends_with(suffix))
}

#[derive(Clone, Copy)]
pub struct PatchControls {
    pub open: Signal<bool>,
    pub all: Signal<bool>,
    pub header: ElementRef,
    pub more: ElementRef,
}

fn metadata(file: &File) -> String {
    let mut info = Vec::new();
    if let Some(from) = &file.renamed_from {
        info.push(format!("Renamed from {from}"));
    }
    match (&file.before_mode, &file.mode) {
        (None, Some(_)) => info.push("New file".to_owned()),
        (Some(_), None) => info.push("Deleted file".to_owned()),
        (Some(a), Some(b)) if a != b => info.push(format!("Mode changed from {a} to {b}")),
        _ => {}
    }
    if file.binary {
        info.push("Binary file".to_owned());
    } else if file.additions + file.deletions > 0 {
        info.push(format!(
            "{} added · {} removed",
            file.additions, file.deletions
        ));
    }
    info.join(" · ")
}

pub fn patch_card(
    file: &File,
    patch: Option<&Patch>,
    controls: PatchControls,
    attribution: View,
    preview_if_missing: Option<DiffFileChange>,
) -> View {
    let PatchControls { open, header, .. } = controls;
    let info = metadata(file);
    let mut card = view()
        .min_w(px(0.))
        .border_t_1()
        .border_color(palette::divider_color())
        .child(
            button()
                .test_id(&format!("diff-trigger-{}", file.path))
                .min_w(px(0.))
                .flex_row()
                .items_center()
                .px(px(12.))
                .py(px(8.))
                .gap(px(6.))
                .element_ref(&header)
                .accessibility_label(format!("Toggle diff for {}, {info}", file.path))
                .expanded(move || Some(open.get()))
                .on_press(move || open.update(|value| *value = !*value))
                .focus_visible(|s| crate::controls::focus_ring(s).outline_offset(px(-2.)))
                .bg(palette::subtle_surface_bg())
                .hover(|s| s.bg(palette::card_inset_bg()))
                .child(dynamic(move || {
                    if open.get() {
                        icons::chevron_down(palette::text_muted()).into_element()
                    } else {
                        icons::chevron_right(palette::text_muted()).into_element()
                    }
                }))
                .child(
                    view()
                        .min_w(px(0.))
                        .flex_1()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.))
                        .items_center()
                        .justify_between()
                        .child(
                            text(file.path.clone())
                                .shrink_and_wrap()
                                .app_class("font-mono")
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(info)
                                .shrink_and_wrap()
                                .text_size(px(13.))
                                .text_color(palette::text_secondary()),
                        ),
                ),
        )
        .child(attribution);
    if !file.complete_patch(patch.map(|p| p.as_slice())) {
        card = card.child(
            text("The complete patch isn’t available for this version.")
                .shrink_and_wrap()
                .text_size(px(13.))
                .text_color(palette::warning_text())
                .p(px(10.)),
        );
        if let Some(saved) = preview_if_missing {
            card = card.child(when(
                move || open.get(),
                move || {
                    view()
                        .min_w(px(0.))
                        .child(
                            text("Working copy preview · Recorded separately and may differ.")
                                .shrink_and_wrap()
                                .text_color(palette::text_secondary())
                                .text_size(px(13.))
                                .px(px(10.)),
                        )
                        .child(preview(&saved))
                },
            ));
        }
    } else if let Some(patch) = patch.filter(|p| !p.is_empty()) {
        let patch = patch.clone();
        let count = file.additions + file.deletions;
        let path = file.path.clone();
        card = card.child(when(
            move || open.get(),
            move || lines(&patch, &path, count, controls),
        ));
    }
    card
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Line(usize),
    Unchanged(u32),
}

// A gap between two hunks and the retained context on either side
// are one unchanged run. A short context line can stand on its own.
fn rows(patch: &[Line]) -> (Vec<Row>, usize) {
    let mut rows = Vec::new();
    let mut old = 0;
    let mut new = 0;
    let mut changes = 0;
    let mut split = None;
    let mut unchanged = 0;
    let mut context = None;
    let flush = |rows: &mut Vec<Row>, n, at| match (n, at) {
        (0, _) => {}
        (1, Some(index)) => rows.push(Row::Line(index)),
        _ => rows.push(Row::Unchanged(n)),
    };
    for (i, line) in patch.iter().enumerate() {
        let skip = line.old.map_or_else(
            || line.new.expect("validated coordinate") - new - 1,
            |n| n - old - 1,
        );
        old = line.old.unwrap_or_else(|| old + skip);
        new = line.new.unwrap_or_else(|| new + skip);
        unchanged += skip;
        if line.old.is_some() && line.new.is_some() {
            unchanged += 1;
            context = Some(i);
        } else {
            flush(&mut rows, unchanged, context);
            unchanged = 0;
            context = None;
            rows.push(Row::Line(i));
            changes += 1;
            if changes == LIMIT {
                split = Some(rows.len());
            }
        }
    }
    flush(&mut rows, unchanged, context);
    let head = split.filter(|_| changes > LIMIT).unwrap_or(rows.len());
    (rows, head)
}

fn lines(patch: &Patch, path: &str, count: usize, controls: PatchControls) -> View {
    let PatchControls { all, more, .. } = controls;
    let (rows, split) = rows(patch);
    let mut body = view().min_w(px(0.)).child(block(&rows[..split], patch));
    if split < rows.len() {
        let patch = patch.clone();
        let path = path.to_owned();
        let label = move || {
            if all.get() {
                "Show fewer lines".to_owned()
            } else {
                format!("Show all {count} changed lines")
            }
        };
        // Never move or replace the button. Its sibling below owns
        // the rest, including its own horizontal scroll position.
        body = body
            .child(
                button()
                    .element_ref(&more)
                    .test_id("patch-more")
                    .self_start()
                    .mx(px(8.))
                    .my(px(4.))
                    .px(px(6.))
                    .py(px(5.))
                    .rounded(px(5.))
                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                    .accessibility_label(move || {
                        Some(SharedString::from(format!("{} for {path}", label())))
                    })
                    .expanded(move || Some(all.get()))
                    .on_press(move || all.update(|v| *v = !*v))
                    .child(
                        text(label)
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::accent_text()),
                    ),
            )
            .child(when(
                move || all.get(),
                move || block(&rows[split..], &patch),
            ));
    }
    body
}

fn block(rows: &[Row], patch: &[Line]) -> impl IntoElement + use<> {
    let extent = signal(0.);
    let width = signal(0.);
    let anchor = element_ref();
    let focused = signal(false);
    anchor.on_focus_in(move || {
        focused.set(true);
        anchor.reveal(
            RevealOptions::default()
                .vertical(ScrollAlignment::Nearest)
                .animated(false),
        );
    });
    anchor.on_focus_out(move || focused.set(false));
    effect(move || {
        if focused.get() {
            let options = KeyOptions {
                repeat: true,
                for_focus: true,
                ..Default::default()
            };
            for (key, by) in [("left", -140.), ("right", 140.)] {
                on_key_with(key, options, move |_| {
                    anchor.scroll_by(Point::new(px(by), px(0.)))
                });
            }
            for (key, x) in [("home", 0.), ("end", f32::MAX)] {
                on_key_with(key, options, move |_| {
                    anchor.scroll_to(Point::new(px(x.min(extent.get_untracked())), px(0.)), false)
                });
            }
        }
    });
    let mut body = view().on_layout(move |b: &Bounds<Points>| extent.set(b.size.width.0));
    for row in rows {
        body = body.child(match *row {
            Row::Line(i) => line(&patch[i]),
            Row::Unchanged(n) => {
                let unit = if n == 1 { "line" } else { "lines" };
                text(format!("{n} unchanged {unit}"))
                    .test_id("patch-gap")
                    .text_size(px(12.))
                    .text_color(palette::text_secondary())
                    .bg(palette::subtle_surface_bg())
                    .px(px(14.))
                    .py(px(4.))
            }
        });
    }
    mono_block(body)
        .test_id("patch-block")
        .min_w(px(0.))
        .element_ref(&anchor)
        .role(AccessibilityRole::Group)
        .label("Diff lines. Use Left and Right, Home or End to scroll sideways.")
        .focusable(move || extent.get() > width.get() + 1.)
        .focus_visible(|s| crate::controls::focus_ring(s).outline_offset(px(-2.)))
        .on_layout(move |b: &Bounds<Points>| width.set(b.size.width.0))
}

fn line(row: &Line) -> Text {
    let (sign, kind, fg, bg) = match (row.old, row.new) {
        (Some(n), None) => (
            "−",
            format!("Removed at line {n}"),
            palette::diff_del_text(),
            palette::diff_del_bg(),
        ),
        (None, Some(n)) => (
            "+",
            format!("Added at line {n}"),
            palette::diff_add_text(),
            palette::diff_add_bg(),
        ),
        (Some(a), Some(b)) => (
            " ",
            format!("Unchanged at lines {a} and {b}"),
            palette::text_primary(),
            palette::card_bg(),
        ),
        _ => unreachable!("validated coordinate"),
    };
    let number = |n: Option<u32>| n.map(|x| x.to_string()).unwrap_or_default();
    let code = row.text.strip_suffix('\n').unwrap_or(&row.text);
    let code = code.strip_suffix('\r').unwrap_or(code);
    text(format!(
        "{:>4} {:>4}  {sign}  {code}",
        number(row.old),
        number(row.new)
    ))
    .label(format!("{kind}, {code}"))
    .test_id("patch-line")
    .selectable(true)
    .text_size(px(12.5))
    .text_color(fg)
    .bg(bg)
    .px(px(12.))
    .py(px(2.))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_documented_names_start_closed() {
        for name in [
            "Cargo.lock",
            "web/yarn.lock",
            "file.pb.go",
            "app.generated.ts",
            "main.min.css",
        ] {
            assert!(closed_by_default(name));
        }
        for name in [
            "src/lock.rs",
            "lock",
            "generated/a.ts",
            "example.lock",
            "yarn.lock.md",
        ] {
            assert!(!closed_by_default(name));
        }
    }

    #[test]
    fn combine_context_and_gaps_across_unequal_old_and_new_coordinates() {
        let patch = [
            (Some(1), None),
            (Some(2), None),
            (Some(3), Some(1)),
            (Some(18), Some(16)),
            (None, Some(17)),
            (Some(19), Some(18)),
        ]
        .map(|(old, new)| Line {
            old,
            new,
            text: String::new(),
        });
        use Row::{Line as At, Unchanged};
        assert_eq!(
            rows(&patch),
            (vec![At(0), At(1), Unchanged(16), At(4), At(5)], 5)
        );
        let mut insert = (1..=16)
            .map(|n| Line {
                old: None,
                new: Some(n),
                text: String::new(),
            })
            .collect::<Vec<_>>();
        assert_eq!(rows(&insert).1, 15);
        insert.pop();
        let (list, head) = rows(&insert);
        assert_eq!(list.len(), head);
    }

    #[test]
    fn metadata_names_non_text_changes_in_words() {
        let mut file = File {
            path: "script".into(),
            renamed_from: Some("old".into()),
            before_mode: Some("100644".into()),
            mode: Some("100755".into()),
            binary: false,
            additions: 0,
            deletions: 0,
            version: "v".into(),
            content: None,
        };
        assert_eq!(
            metadata(&file),
            "Renamed from old · Mode changed from 100644 to 100755"
        );
        file.renamed_from = None;
        assert_eq!(metadata(&file), "Mode changed from 100644 to 100755");
        file.binary = true;
        file.mode = None;
        assert_eq!(metadata(&file), "Deleted file · Binary file");
    }
}
