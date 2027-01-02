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
mod stops;
pub(super) use options::details;

#[derive(Clone, Copy)]
struct Board {
    page: Page,
    width: Signal<i32>,
    open: Signal<BTreeSet<NodePath>>,
    selected: Memo<Option<usize>>,
    active: Memo<Option<usize>>,
    /// Only follow progress until the reader has decided where to look.
    reading: Signal<bool>,
    focused: Signal<Option<usize>>,
    jump: Signal<Option<usize>>,
}
fn selected(page: Page) -> Option<usize> {
    let selection = page.selection.get()?;
    page.route.with(|p| match &selection {
        nav::Selection::Step(key) | nav::Selection::Upcoming(key, _) => {
            p.stops.iter().position(|s| &s.key == key)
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
                let current = p.stops.iter().position(|s| {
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
        self.jump.set(Some(id));
        nav::inspect(self.target(id));
    }
    fn metrics(self) -> Metrics {
        Metrics::new(self.width.get().max(64) as f32)
    }
}

fn reveal(anchor: ElementRef) {
    anchor.reveal(
        RevealOptions::default()
            .vertical(ScrollAlignment::Nearest)
            .animated(false),
    );
}

pub(super) fn panel(page: Page) -> impl IntoElement {
    let board = Board::new(page);
    let id = page.id.get_untracked();
    let sections = computed(move || {
        page.route.with(|p| {
            p.parts()
                .into_iter()
                .map(|p| p.map(str::to_owned))
                .collect::<Vec<_>>()
        })
    });
    remembered_scroll(&id, "route")
        .test_id("rp-route-scroll")
        .on_wheel(move |_: &nsh_core::WheelEvent| board.read(true))
        .on_layout(move |b: &Bounds<Points>| {
            let width = (b.size.width.0 - 24.).floor() as i32;
            if width > 0 && board.width.get_untracked() != width {
                board.width.set(width)
            }
        })
        .child(
            view()
                .min_w(px(0.))
                .p(px(12.))
                .gap(px(10.))
                .child(
                    inspector::link("Follow current work", move || {
                        board.read(false);
                        nav::select(None);
                        if let Some(i) = board.active.get_untracked() {
                            board.jump.set(Some(i))
                        }
                    })
                    .test_id("rp-route-follow")
                    .disabled(move || board.active.get().is_none()),
                )
                .child(when(
                    move || sections.with(Vec::is_empty),
                    || inspector::body("No route recorded yet."),
                ))
                .child(each(
                    move || sections.get(),
                    |p: &Option<String>| p.clone(),
                    move |key, _| {
                        let name = key.get_untracked();
                        let mut block = view().min_w(px(0.)).gap(px(6.));
                        if let Some(title) = &name {
                            block = block
                                .child(inspector::label(title).role(AccessibilityRole::Header));
                        }
                        block.child(section(board, name))
                    },
                ))
                .child(ink::legend(page)),
        )
}

fn section(board: Board, part: Option<String>) -> impl IntoElement {
    let layout = computed(move || {
        board.page.route.with(|p| {
            board
                .open
                .with(|expanded| Arc::new(p.part_open(board.metrics(), part.as_deref(), expanded)))
        })
    });
    view()
        .test_id("rp-map")
        .rounded(px(14.))
        .bg(palette::subtle_surface_bg())
        .min_w(px(0.))
        .h(move || px(layout.with(|l| l.height.max(2.))))
        .child(ink::tracks(board.page, layout))
        .child(stops::controls(board, layout))
}
