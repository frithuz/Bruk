//! Durations have their own labeled row outside the future boxes.
//! Empty cells still occupy a column so values never slide under an
//! adjacent step, including when narrow windows wrap onto a new line.
use super::*;
use factory_workflows::run_description::StepKey;
use nav::{
    Selection,
    history::{RUN_WINDOW, Range},
};

fn words(range: Range) -> String {
    if range.longest_ms < 60_000 {
        return "Under 1 min".to_owned();
    }
    let minutes = |ms: u64| ms.saturating_add(30_000) / 60_000;
    let lo = minutes(range.shortest_ms);
    let hi = minutes(range.longest_ms);
    if lo == hi {
        format!("About {lo} min")
    } else if lo == 0 {
        format!("Under 1 min to {hi} min")
    } else {
        format!("{lo} to {hi} min")
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Cell {
    title: String,
    range: Option<Range>,
}

fn cells(board: Board) -> Vec<Cell> {
    board.page.history.with(|history| {
        board.ahead.with(|a| {
            let cells: Vec<_> = a
                .jobs
                .iter()
                .map(|j| Cell {
                    title: j.title.clone(),
                    range: j
                        .kind
                        .as_deref()
                        .and_then(|kind| history.get(&j.path, kind)),
                })
                .collect();
            if cells.iter().any(|c| c.range.is_some()) {
                cells
            } else {
                Vec::new()
            }
        })
    })
}

fn row(board: Board, cells: Vec<Cell>, inline: bool) -> View {
    let mut line = view()
        .test_id("rp-history")
        .min_w(px(0.))
        .py(px(6.))
        .gap(px(5.));
    let heading = inspector::body("In past runs").font_weight(FontWeight::SEMIBOLD);
    if inline {
        line = line
            .flex_row()
            .gap(px(0.))
            .role(AccessibilityRole::Row)
            .child(
                view()
                    .w(move || px(board.columns.get().who + board.columns.get().track))
                    .role(AccessibilityRole::Cell)
                    .justify_center()
                    .child(heading),
            );
    } else {
        line = line.child(heading.role(AccessibilityRole::Header));
    }
    let mut spans = view().flex_row().flex_wrap().min_w(px(0.));
    if inline {
        spans = spans.w(move || px(board.columns.get().side));
    }
    for column in cells {
        let mut cell = view()
            .w(move || px(board.columns.get().cell))
            .px(px(4.))
            .py(px(3.))
            .gap(px(3.));
        if let Some(range) = column.range {
            let value = format!("{} · {} runs", words(range), range.runs);
            cell = cell
                .test_id("rp-history-cell")
                .role(if inline {
                    AccessibilityRole::Cell
                } else {
                    AccessibilityRole::Group
                })
                .label(format!("{} in past runs · {value}", column.title));
            let mut contents = view()
                .gap(px(3.))
                .min_w(px(0.))
                .accessibility_elements_hidden(true);
            if !inline {
                contents =
                    contents.child(inspector::body(column.title).font_weight(FontWeight::SEMIBOLD));
            }
            cell = cell.child(contents.child(inspector::body(value)));
        }
        spans = spans.child(cell);
    }
    line.child(spans)
}

pub(super) fn inline(board: Board) -> impl IntoElement {
    let values = computed(move || cells(board));
    let wide = computed(move || board.columns.get().side > 0.);
    dynamic(move || {
        let values = values.get();
        (wide.get() && !values.is_empty()).then(|| row(board, values, true))
    })
}

pub(super) fn below(board: Board) -> impl IntoElement {
    let values = computed(move || cells(board));
    let wide = computed(move || board.columns.get().side > 0.);
    dynamic(move || {
        let values = values.get();
        if values.is_empty() {
            return None;
        }
        let mut block = view().min_w(px(0.)).gap(px(6.));
        if !wide.get() {
            block = block.child(row(board, values, false));
        }
        Some(block.child(inspector::body(format!(
            "History comes from up to the last {RUN_WINDOW} finished runs of this workflow in this project, excluding this run and time spent waiting. It doesn’t account for the current workload."
        )).test_id("rp-history-note")))
    })
}

fn selected(page: Page) -> Option<Range> {
    if page.screen.get() != Screen::Main(Main::Timeline) {
        return None;
    }
    let which = page.selection.get();
    page.run.with(|r| {
        page.description.with(|d| {
            if r.execution_state.is_terminal() {
                return None;
            }
            if let Some(v) = inspector::chosen(&which, r, d) {
                if !inspector::live(v.status) {
                    return None;
                }
                let StepKey::Path(path) = &d.steps[v.step].key else {
                    return None;
                };
                page.history.with(|h| h.get(path, &v.kind))
            } else {
                let Some(
                    Selection::Upcoming(StepKey::Path(path), _)
                    | Selection::Step(StepKey::Path(path)),
                ) = &which
                else {
                    return None;
                };
                let next = d.upcoming.steps.iter().find(|n| n.path == *path)?;
                page.history
                    .with(|h| h.get(path, next.step_kind.as_deref()?))
            }
        })
    })
}
pub(in crate::run_page) fn inspector_line(page: Page) -> impl IntoElement {
    let value = computed(move || selected(page));
    dynamic(move || {
        let range = value.get()?;
        Some(
            inspector::body(format!(
                "In past runs · {} from {} runs",
                words(range),
                range.runs
            ))
            .test_id("rp-inspector-history"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rounded_minutes_do_not_disguise_short_runs() {
        let value = |shortest_ms, longest_ms| {
            words(Range {
                shortest_ms,
                longest_ms,
                runs: 4,
            })
        };
        assert_eq!(value(0, 59_999), "Under 1 min");
        assert_eq!(value(0, 120_000), "Under 1 min to 2 min");
        assert_eq!(value(150_000, 209_999), "About 3 min");
        assert_eq!(value(90_001, 231_000), "2 to 4 min");
    }
}
