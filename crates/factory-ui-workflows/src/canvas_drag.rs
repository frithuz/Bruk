//! Dragging the workflow editor's steps and blocks on its canvas to reorder them (BRUK-217).
//!
//! A card claims the touches of a gesture with the core's responder once the pointer has moved
//! [`DRAG_SLOP`] from where it went down, as nsh-base's dock drags a tab: a click still selects
//! it, and scrolling still scrolls the canvas, since its press is cancelled only once the drag
//! takes the touches. A step's card inside a block is asked before the block's, so the step is
//! what moves. The grant measures the canvas's lists of steps and their cards in the root view's
//! coordinates, with the canvas's scroll view and its content, in one task whose answers come with
//! the next commit. Each move resolves the slot the pointer is at from those bounds: the innermost
//! list under it (only the spine for a block of the workflow's own, which never goes inside
//! another), and in it the slot before the first card whose middle is below the pointer. A line
//! marks that slot while the workflow takes the item there, and the dragged card shows dimmed.
//! Near the canvas's top or bottom edge the canvas scrolls on its own, as nsh-base's editors do
//! while a drag selects text. The release moves the item through the store, which changes nothing
//! for a drop where it was and says why for one it refuses; Escape, or the system taking the
//! touches away, drops nothing.

use std::time::Duration;

use factory_store as store;
use factory_ui_kit::palette;
use factory_workflows::{DropSlot, EditorNode, MoveOutcome, StepList, WorkflowEditorDocument};
use nsh_core::geometry::size;
use nsh_core::prelude::*;

/// How far the pointer moves on a card before it drags it, as far as on a dock's tab.
const DRAG_SLOP: f32 = 4.0;
/// How the dragged card shows while it's dragged.
const DRAGGED_OPACITY: f32 = 0.4;
/// How thick the line marking the slot is.
const LINE_THICKNESS: f32 = 3.0;
/// How far in from its list's sides the line starts and ends.
const LINE_INSET: f32 = 4.0;
/// How often a drag near the canvas's top or bottom edge scrolls it (about a frame).
const AUTOSCROLL_PERIOD: Duration = Duration::from_millis(16);
/// How far inside the canvas's top and bottom edges a drag starts scrolling it.
const AUTOSCROLL_INNER_ZONE: f32 = 32.0;
/// Points scrolled per period at the edge, and at the end of the ramp past it.
const AUTOSCROLL_MIN_SPEED: f32 = 12.0;
const AUTOSCROLL_MAX_SPEED: f32 = 64.0;
/// How far past the inner zone the speed ramps up to [`AUTOSCROLL_MAX_SPEED`].
const AUTOSCROLL_OUTER_RAMP: f32 = 80.0;

/// How far to scroll per period while a drag is at `position` down a viewport `length` tall:
/// down past `length` less the inner zone, up before the inner zone, faster the farther out, and
/// not at all in between, as nsh-base's editors scroll (its `edge_speed`, which it keeps to
/// itself).
fn edge_speed(position: f32, length: f32) -> f32 {
    if length <= 0.0 {
        return 0.0;
    }
    let inner = AUTOSCROLL_INNER_ZONE.min(length / 4.0);
    let ramp = |past: f32| {
        let t = (past / (inner + AUTOSCROLL_OUTER_RAMP)).min(1.0);
        AUTOSCROLL_MIN_SPEED + t * (AUTOSCROLL_MAX_SPEED - AUTOSCROLL_MIN_SPEED)
    };
    let end = length - inner;
    if position > end {
        ramp(position - end)
    } else if position < inner {
        -ramp(inner - position)
    } else {
        0.0
    }
}

/// A list of steps on the canvas as it is drawn, for a drag to measure.
#[derive(Clone)]
pub(crate) struct CanvasList {
    list: StepList,
    /// Its view: a drop over it lands in it.
    area: ElementRef,
    /// Its cards top to bottom, each with its place in the list.
    cards: Vec<(usize, ElementRef)>,
    /// What comes under its last card (its + Add step), when something does.
    end: Option<ElementRef>,
    /// How many it holds: the place past its last.
    len: usize,
    /// The space between two of its cards, where the line goes.
    gap: f32,
}

impl CanvasList {
    /// `list`, drawn in `area` with `gap` between its cards, holding `len`.
    pub(crate) fn new(list: StepList, area: ElementRef, len: usize, gap: f32) -> Self {
        Self {
            list,
            area,
            cards: Vec::new(),
            end: None,
            len,
            gap,
        }
    }

    /// Its next card, `card`, of what is at `index` in it.
    pub(crate) fn card(&mut self, index: usize, card: ElementRef) {
        self.cards.push((index, card));
    }

    /// What comes under its last card.
    pub(crate) fn end(&mut self, end: ElementRef) {
        self.end = Some(end);
    }
}

/// A list of steps where the drag measured it, in the root view's coordinates.
struct MeasuredList {
    list: StepList,
    area: Bounds<Points>,
    cards: Vec<(usize, Bounds<Points>)>,
    end: Option<Bounds<Points>>,
    len: usize,
    gap: f32,
}

/// What a drag measured as it began.
struct Measured {
    lists: Vec<MeasuredList>,
    /// The canvas's content, which the line is placed in.
    content: Bounds<Points>,
    /// The canvas's scroll view.
    viewport: Bounds<Points>,
    /// How far the canvas was scrolled then, and how far it scrolls at most.
    scrolled: f32,
    max_scroll: f32,
    /// The workflow then, which says where the dragged item can go.
    doc: WorkflowEditorDocument,
    /// Whether the dragged item is a block of the workflow's own, which moves only on the spine.
    block: bool,
}

/// A drag going on.
#[derive(Debug, Clone, PartialEq)]
struct Dragging {
    /// The step or block dragged, by its id.
    item: String,
    /// The pointer, in the root view's coordinates.
    pointer: Point<Points>,
    /// Where it would land.
    target: Option<DropSlot>,
    /// The line marking the target, in the canvas content's coordinates, while the workflow takes
    /// the item there.
    line: Option<Bounds<Points>>,
}

/// The canvas scrolling on its own while a drag is near its top or bottom edge.
#[derive(Default)]
struct AutoScroll {
    /// The pointer's last position in the root view.
    page: Point<Points>,
    /// How far each period scrolls.
    speed: f32,
    /// The timer, while it scrolls.
    task: Option<Spawned<()>>,
}

/// The drags of the workflow editor's canvas.
#[derive(Clone, Copy)]
pub(crate) struct CanvasDrag {
    dragging: Signal<Option<Dragging>>,
    /// The lists of steps drawn on the canvas now.
    lists: Stored<Vec<CanvasList>>,
    measured: Stored<Option<Measured>>,
    /// Counts the drags, so a measurement that comes after its drag ended is dropped.
    generation: Stored<u64>,
    /// The canvas's scroll view, and its content.
    pub(crate) scroll: ElementRef,
    pub(crate) content: ElementRef,
    /// How far the canvas is scrolled.
    scrolled: Stored<f32>,
    autoscroll: Stored<AutoScroll>,
}

impl CanvasDrag {
    pub(crate) fn new() -> Self {
        Self {
            dragging: signal(None),
            lists: stored(Vec::new()),
            measured: stored(None),
            generation: stored(0),
            scroll: element_ref(),
            content: element_ref(),
            scrolled: stored(0.0),
            autoscroll: stored(AutoScroll::default()),
        }
    }

    /// Forgets the lists drawn before: the canvas is drawn anew.
    pub(crate) fn clear_lists(self) {
        self.lists.replace(Vec::new());
    }

    /// `list` is drawn on the canvas.
    pub(crate) fn add_list(self, list: CanvasList) {
        self.lists.with(|lists| lists.push(list));
    }

    /// The canvas scrolled.
    pub(crate) fn scrolled(self, event: &ScrollEvent) {
        self.scrolled.replace(event.offset.y.0);
    }

    /// Whether the step or block `id` is being dragged (tracked).
    fn is_dragged(self, id: &str) -> bool {
        self.dragging
            .with(|dragging| dragging.as_ref().is_some_and(|d| d.item == id))
    }

    /// `card`, the view of the step or block `id` with its handlers under it, as something to
    /// drag: it shows dimmed while it's dragged.
    pub(crate) fn draggable(self, id: &str, card: View) -> View {
        let (granted, dimmed) = (id.to_owned(), id.to_owned());
        card.claim_touches(TouchClaim::on_move().ask(move |request: &ClaimRequest| {
            let moved = request.event.gesture.delta;
            if moved.x.0.hypot(moved.y.0) >= DRAG_SLOP {
                request.claim();
            }
        }))
        .keep_touches(true)
        .on_responder_grant(move |e: &ResponderEvent| self.start(&granted, e.page))
        .on_responder_move(move |e: &ResponderEvent| self.move_to(e.page))
        .on_responder_release(move |e: &ResponderEvent| self.drop_at(e.page))
        .on_responder_terminate(move |_: &ResponderEvent| self.cancel())
        .style_with(move |s| {
            if self.is_dragged(&dimmed) {
                s.opacity(DRAGGED_OPACITY)
            } else {
                s
            }
        })
    }

    /// Escape drops nothing while a drag goes on.
    pub(crate) fn bind_escape(self) {
        effect(move || {
            if self.dragging.with(Option::is_none) {
                return;
            }
            on_key_with("escape", KeyOptions::default(), move |_| self.cancel());
        });
    }

    /// The line marking the slot the drag would land in, over the canvas's content.
    pub(crate) fn drop_line(self) -> impl IntoElement {
        let line = computed(move || {
            self.dragging
                .with(|dragging| dragging.as_ref().and_then(|d| d.line))
        });
        when(
            move || line.with(Option::is_some),
            move || {
                view()
                    .test_id("wfe-drop-indicator")
                    .absolute()
                    .pointer_events(PointerEvents::None)
                    .rounded_full()
                    .bg(palette::link_blue())
                    .style_with(move |s| match line.get() {
                        Some(at) => s
                            .left(at.origin.x)
                            .top(at.origin.y)
                            .w(at.size.width)
                            .h(at.size.height),
                        None => s,
                    })
            },
        )
    }

    /// A drag of the step or block `id` began at `page`: the canvas's lists are measured.
    fn start(self, id: &str, page: Point<Points>) {
        self.stop_autoscroll();
        let generation = self.generation.with(|g| {
            *g += 1;
            *g
        });
        self.measured.replace(None);
        self.dragging.set(Some(Dragging {
            item: id.to_owned(),
            pointer: page,
            target: None,
            line: None,
        }));
        let doc = store::active_workflow_editor();
        let block = match doc.locate(id) {
            Some((StepList::Spine, at)) => !matches!(doc.nodes.get(at), Some(EditorNode::Step(_))),
            _ => false,
        };
        let lists = self.lists.with(|lists| lists.clone());
        let (scroll, content) = (self.scroll, self.content);
        spawn(async move {
            let viewport = scroll.measure();
            let content = content.measure();
            let pending: Vec<_> = lists
                .iter()
                .map(|list| {
                    let cards: Vec<_> = list
                        .cards
                        .iter()
                        .map(|(index, card)| (*index, card.measure()))
                        .collect();
                    (
                        list.area.measure(),
                        cards,
                        list.end.map(|end| end.measure()),
                    )
                })
                .collect();
            let (Some(viewport), Some(content)) = (viewport.await, content.await) else {
                return;
            };
            let mut measured = Vec::with_capacity(lists.len());
            for (list, (area, cards, end)) in lists.into_iter().zip(pending) {
                let Some(area) = area.await else {
                    continue;
                };
                let mut bounds = Vec::with_capacity(cards.len());
                for (index, card) in cards {
                    if let Some(card) = card.await {
                        bounds.push((index, page_bounds(card)));
                    }
                }
                let end = match end {
                    Some(end) => end.await.map(page_bounds),
                    None => None,
                };
                measured.push(MeasuredList {
                    list: list.list,
                    area: page_bounds(area),
                    cards: bounds,
                    end,
                    len: list.len,
                    gap: list.gap,
                });
            }
            if self.generation.get() != generation {
                return;
            }
            let (viewport, content) = (page_bounds(viewport), page_bounds(content));
            let scrolled = (viewport.origin.y - content.origin.y).0.max(0.0);
            self.scrolled.replace(scrolled);
            self.measured.replace(Some(Measured {
                lists: measured,
                content,
                viewport,
                scrolled,
                max_scroll: (content.size.height - viewport.size.height).0.max(0.0),
                doc,
                block,
            }));
            let pointer = self
                .dragging
                .with_untracked(|dragging| dragging.as_ref().map(|d| d.pointer));
            if let Some(pointer) = pointer {
                self.move_to(pointer);
            }
        });
    }

    /// The pointer moved to `page`: where the drag would land.
    fn move_to(self, page: Point<Points>) {
        let Some(dragging) = self.dragging.get_untracked() else {
            return;
        };
        let (target, line) = self.resolve(&dragging.item, page);
        self.dragging.set(Some(Dragging {
            pointer: page,
            target,
            line,
            ..dragging
        }));
        self.follow_edge(page);
    }

    /// The pointer lifted at `page`: the item moves where it lands.
    fn drop_at(self, page: Point<Points>) {
        self.move_to(page);
        let dropped = self.dragging.with_untracked(|dragging| {
            let dragging = dragging.as_ref()?;
            Some((dragging.item.clone(), dragging.target.clone()?))
        });
        batch(|| {
            self.cancel();
            if let Some((id, slot)) = dropped {
                store::move_workflow_editor_item(&id, &slot);
            }
        });
    }

    /// The drag ends, dropping nothing.
    fn cancel(self) {
        self.stop_autoscroll();
        self.generation.with(|g| *g += 1);
        self.measured.replace(None);
        self.dragging.set(None);
    }

    /// Where the item `id` would land with the pointer at `page`, and the line marking it while
    /// the workflow takes it there.
    fn resolve(self, id: &str, page: Point<Points>) -> (Option<DropSlot>, Option<Bounds<Points>>) {
        let scrolled = self.scrolled.get();
        self.measured.with(|measured| {
            let Some(measured) = measured.as_ref() else {
                return (None, None);
            };
            // The pointer among the bounds as they were measured, before the canvas scrolled
            // since.
            let at = point(page.x, page.y + px(scrolled - measured.scrolled));
            let size_of = |bounds: &Bounds<Points>| bounds.size.width.0 * bounds.size.height.0;
            let Some(list) = measured
                .lists
                .iter()
                .filter(|list| !measured.block || list.list == StepList::Spine)
                .filter(|list| list.area.contains(&at))
                .min_by(|a, b| size_of(&a.area).total_cmp(&size_of(&b.area)))
            else {
                return (None, None);
            };
            let next = list
                .cards
                .iter()
                .position(|(_, card)| card.center().y > at.y);
            let slot = DropSlot {
                list: list.list.clone(),
                index: next.map_or(list.len, |at| list.cards[at].0),
            };
            if let MoveOutcome::Refused(_) = measured.doc.check_move(id, &slot) {
                return (Some(slot), None);
            }
            let y = match (next, list.cards.last(), list.end) {
                (Some(0), _, _) => list.cards[0].1.top().0 - list.gap / 2.0,
                (Some(at), _, _) => {
                    (list.cards[at - 1].1.bottom().0 + list.cards[at].1.top().0) / 2.0
                }
                (None, Some((_, last)), Some(end)) => (last.bottom().0 + end.top().0) / 2.0,
                (None, Some((_, last)), None) => last.bottom().0 + list.gap / 2.0,
                (None, None, Some(end)) => end.top().0 - list.gap / 2.0,
                (None, None, None) => list.area.center().y.0,
            };
            let width = (list.area.size.width.0 - 2.0 * LINE_INSET).max(0.0);
            let line = Bounds {
                origin: point(
                    px(list.area.left().0 + LINE_INSET) - measured.content.origin.x,
                    px(y - LINE_THICKNESS / 2.0) - measured.content.origin.y,
                ),
                size: size(px(width), px(LINE_THICKNESS)),
            };
            (Some(slot), Some(line))
        })
    }

    /// Starts, changes or stops scrolling the canvas as a drag at `page` nears or leaves its top
    /// or bottom edge.
    fn follow_edge(self, page: Point<Points>) {
        let edge = self.measured.with(|measured| {
            measured
                .as_ref()
                .map(|measured| (measured.viewport, measured.max_scroll))
        });
        let speed = match edge {
            Some((viewport, max)) if max > 0.0 => {
                edge_speed((page.y - viewport.origin.y).0, viewport.size.height.0)
            }
            _ => 0.0,
        };
        if speed == 0.0 {
            self.stop_autoscroll();
            return;
        }
        let start = self.autoscroll.with(|auto| {
            auto.page = page;
            auto.speed = speed;
            auto.task.is_none()
        });
        if start {
            let task = set_interval(AUTOSCROLL_PERIOD, move || self.autoscroll_tick());
            self.autoscroll.with(|auto| auto.task = Some(task));
        }
    }

    /// A period of scrolling while dragging: the canvas moves by the speed, within its content,
    /// and where the drag would land follows the pointer.
    fn autoscroll_tick(self) {
        if self.dragging.with_untracked(Option::is_none) {
            self.stop_autoscroll();
            return;
        }
        let (page, speed) = self.autoscroll.with(|auto| (auto.page, auto.speed));
        let Some(max) = self
            .measured
            .with(|measured| measured.as_ref().map(|measured| measured.max_scroll))
        else {
            return;
        };
        let from = self.scrolled.get();
        let to = (from + speed).clamp(0.0, max);
        if to != from {
            self.scrolled.replace(to);
            self.scroll.scroll_to(point(px(0.0), px(to)), false);
            self.move_to(page);
        }
    }

    fn stop_autoscroll(self) {
        let task = self.autoscroll.with(|auto| {
            auto.speed = 0.0;
            auto.task.take()
        });
        if let Some(task) = task {
            task.cancel();
        }
    }
}

/// A measured view's bounds in the root view's coordinates.
fn page_bounds(measurement: Measurement) -> Bounds<Points> {
    Bounds {
        origin: measurement.page,
        size: measurement.frame.size,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drag_scrolls_the_canvas_faster_the_nearer_it_comes_to_an_edge() {
        let length = 600.0;
        assert_eq!(edge_speed(300.0, length), 0.0);
        assert_eq!(edge_speed(AUTOSCROLL_INNER_ZONE, length), 0.0);
        assert_eq!(edge_speed(length - AUTOSCROLL_INNER_ZONE, length), 0.0);

        let down_in = edge_speed(length - 8.0, length);
        let down_out = edge_speed(length + 40.0, length);
        assert!(
            down_in >= AUTOSCROLL_MIN_SPEED && down_in < down_out,
            "{down_in} {down_out}"
        );
        assert_eq!(edge_speed(length + 1000.0, length), AUTOSCROLL_MAX_SPEED);

        let up_in = edge_speed(8.0, length);
        let up_out = edge_speed(-40.0, length);
        assert!(
            up_in <= -AUTOSCROLL_MIN_SPEED && up_out < up_in,
            "{up_in} {up_out}"
        );
        assert_eq!(edge_speed(-1000.0, length), -AUTOSCROLL_MAX_SPEED);

        // A short canvas keeps its middle still.
        assert_eq!(edge_speed(50.0, 100.0), 0.0);
        assert_eq!(edge_speed(10.0, 0.0), 0.0);
    }
}
