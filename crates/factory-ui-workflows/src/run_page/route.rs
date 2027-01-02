//! Selectable native stops over a non-interactive track drawing.
//! Key by logical identity to preserve focus through progress and reflow.
use super::*;
pub(super) use factory_workflows::run_description::map::Plan;
use factory_workflows::{
    NodePath,
    run_description::map::{self, Destination, Layout, Metrics, Rect, State, Travel},
};
use std::collections::BTreeSet;

mod ink;
mod options;
mod parts;
mod stops;
pub(super) use options::details;

#[derive(Clone, Copy)]
struct Board {
    page: Page,
    width: Signal<i32>,
    open: Signal<BTreeSet<NodePath>>,
    selected: Memo<Option<usize>>,
    parts: Signal<nav::RouteParts>,
    heading: Signal<Option<ElementRef>>,
    active: Memo<Option<usize>>,
    /// Only follow progress until the reader has decided where to look.
    reading: Signal<bool>,
    focused: Signal<Option<usize>>,
    jump: Signal<Option<usize>>,
}
fn selected(page: Page) -> Option<usize> {
    let selection = page.selection.get()?;
    page.route.with(|p| match &selection {
        nav::Selection::Step(key) | nav::Selection::Upcoming(key, _)
            if p.stops.iter().any(|s| &s.key == key) =>
        {
            p.stops.iter().rposition(|s| &s.key == key)
        }
        _ => page.description.with(|d| {
            page.run.with(|r| {
                let visit = inspector::chosen(&Some(selection), r, d)?;
                p.stops
                    .iter()
                    .position(|s| s.visits.iter().any(|&at| d.visits[at].id == visit.id))
            })
        }),
    })
}
fn active(page: Page) -> Option<usize> {
    page.route.with(|p| {
        page.run.with(|r| {
            page.description.with(|d| {
                let find = |state| p.progress.marks.iter().position(|m| m.state == state);
                let current = p.stops.iter().rposition(|s| {
                    s.visits
                        .last()
                        .is_some_and(|&i| d.visits[i].row == r.active_step_index)
                });
                find(State::NeedsYou)
                    .or_else(|| p.progress.marks.iter().position(|m| m.ended_here))
                    .or_else(|| {
                        current.filter(|&id| {
                            matches!(p.progress.marks[id].state, State::Now | State::Held)
                        })
                    })
                    .or_else(|| find(State::Now))
                    .or(current)
            })
        })
    })
}

impl Board {
    fn new(page: Page) -> Self {
        let id = page.id.get_untracked();
        let mut open = nav::recall(&id, |m| {
            m.folds
                .iter()
                .filter_map(|s| s.strip_prefix("lanes:")?.parse::<NodePath>().ok())
                .collect::<BTreeSet<_>>()
        });
        if let Some(at) = nsh_core::element::untracked(|| selected(page)) {
            page.route.with_untracked(|p| {
                open.extend(
                    p.parallel
                        .iter()
                        .filter(|g| g.jobs().any(|n| n == at))
                        .map(|g| g.path.clone()),
                )
            });
        }
        Self {
            page,
            parts: signal(nav::recall(&id, |m| m.parts.clone())),
            heading: signal(None),
            width: signal(0),
            open: signal(open),
            selected: computed(move || selected(page)),
            active: computed(move || active(page)),
            reading: signal(nav::recall(&id, |m| m.folds.contains("map-reading"))),
            focused: signal(None),
            jump: signal(None),
        }
    }
    fn read(self, value: bool) {
        if self.reading.get_untracked() == value {
            return;
        }
        self.reading.set(value);
        nav::remember(&self.page.id.get_untracked(), |m| {
            if value {
                m.folds.insert("map-reading".into());
            } else {
                m.folds.remove("map-reading");
            }
        });
    }
    fn target(self, id: usize) -> nav::Selection {
        self.page.route.with_untracked(|p| {
            let s = &p.stops[id];
            self.page.description.with_untracked(|d| {
                if let Some(&n) = s.visits.last() {
                    nav::Selection::Visit(d.visits[n].id.clone())
                } else {
                    nav::Selection::Step(s.key.clone())
                }
            })
        })
    }
    fn go(self, id: usize) {
        self.page.route.with_untracked(|p| {
            self.open.update(|set| {
                set.extend(
                    p.parallel
                        .iter()
                        .filter(|g| g.jobs().any(|job| job == id))
                        .map(|g| g.path.clone()),
                )
            });
        });
        self.pin(id);
        self.read(false);
        self.jump.set(Some(id));
        nav::inspect(self.target(id));
    }
    fn metrics(self) -> Metrics {
        let mut m = Metrics::new(self.width.get().max(64) as f32);
        let scale = nsh_core::element::font_scaling()
            .multiplier(px(15.))
            .max(1.);
        m.line *= scale;
        m.em *= scale;
        m
    }
}

pub(super) fn panel(page: Page) -> impl IntoElement {
    let board = Board::new(page);
    let id = page.id.get_untracked();
    board.watch_selection();
    remembered_scroll(&id, "route")
        .test_id("rp-route-scroll")
        .on_wheel(move |_: &nsh_core::WheelEvent| board.read(true))
        .child(
            view()
                .min_w(px(0.))
                .p(px(12.))
                .gap(px(10.))
                .child(source(page))
                .child(parts::panel(board))
                .child(options::bypasses(page))
                .child(when(
                    move || page.route.with(|p| p.simple != Some(map::Simple::Recorded)),
                    move || ink::legend(page),
                )),
        )
}

fn source(page: Page) -> impl IntoElement {
    let message = computed(move || {
        let kind = page.route.with(|p| p.simple);
        let saved = page.run.with(|r| r.chart.is_some());
        match (kind, saved) {
            (Some(map::Simple::Recorded), false) => Some(
                "This run was saved without its route, so steps are shown in the order they ran.",
            ),
            (Some(map::Simple::Recorded), true) => {
                Some("The saved route is incomplete, so steps are shown in the order they ran.")
            }
            (Some(map::Simple::Incomplete), _) => {
                Some("The saved route is incomplete. Select a stop to see its recorded visits.")
            }
            _ => None,
        }
    });
    dynamic(move || {
        message
            .get()
            .map(|s| inspector::body(s).test_id("rp-route-source"))
    })
}

fn section(board: Board, part: Option<String>) -> impl IntoElement {
    let label = part
        .as_ref()
        .map(|name| format!("Route stops in {name}"))
        .unwrap_or_else(|| "Route stops".into());
    let layout = computed(move || {
        board.page.route.with(|p| {
            board
                .open
                .with(|expanded| Arc::new(p.part_open(board.metrics(), part.as_deref(), expanded)))
        })
    });
    view()
        .test_id("rp-map")
        .role(AccessibilityRole::List)
        .label(label)
        .rounded(px(14.))
        .bg(palette::subtle_surface_bg())
        .min_w(px(0.))
        .h(move || px(layout.with(|l| l.height.max(2.))))
        .child(ink::tracks(board.page, layout))
        .child(stops::controls(board, layout))
}
