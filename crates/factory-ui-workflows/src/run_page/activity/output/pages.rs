//! Page positions are cheap to keep. Retain a small window of text,
//! so even End on a huge log doesn't require it all in memory.
use super::*;
use nsh_core::element::{KeyOptions, on_key_with};
use reader::{Block, Position};
use std::collections::VecDeque;

#[derive(Clone)]
struct Span {
    first: usize,
    position: Position,
    blocks: Option<Arc<Vec<Block>>>,
}

#[derive(Clone, Default)]
struct Pages {
    spans: Vec<Span>,
    recent: VecDeque<usize>,
    bytes: usize,
    count: usize,
    has_stdout: bool,
    has_stderr: bool,
    more: Option<Position>,
}
impl Pages {
    fn index(&self, i: usize) -> Option<usize> {
        self.spans.partition_point(|s| s.first <= i).checked_sub(1)
    }
    fn block(&self, i: usize) -> Option<Block> {
        let page = self.spans.get(self.index(i)?)?;
        page.blocks.as_ref()?.get(i - page.first).cloned()
    }
    fn keep(&mut self, index: usize, blocks: Vec<Block>) {
        let size = blocks.iter().map(|b| b.text.len()).sum::<usize>();
        self.spans[index].blocks = Some(Arc::new(blocks));
        if index == 0 {
            return;
        }
        self.recent.push_back(index);
        self.bytes += size;
        while self.bytes > 2 * 1024 * 1024
            && let Some(i) = self.recent.pop_front()
        {
            if let Some(old) = self.spans[i].blocks.take() {
                self.bytes -= old.iter().map(|b| b.text.len()).sum::<usize>();
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ResultView {
    log: Log,
    viewport: Signal<f32>,
    entry: EntryId,
    owner: Owner,
    list: ElementRef,
    offset: Signal<f32>,
    horizontal: Signal<f32>,
    generation: Signal<u64>,
    pages: Signal<Pages>,
    to_end: Signal<bool>,
    pub state: Signal<Option<State>>,
    pub busy: Signal<bool>,
    pub has_target: Signal<bool>,
}
impl ResultView {
    pub fn new(log: Log, entry: EntryId) -> Self {
        Self {
            log,
            viewport: signal(264.),
            entry,
            owner: Owner::current(),
            list: element_ref(),
            offset: signal(0.),
            horizontal: signal(0.),
            pages: signal_with(Pages::default(), SignalEquals::Never),
            generation: signal(0),
            state: signal(None),
            busy: signal(false),
            to_end: signal(false),
            has_target: signal(false),
        }
    }
    pub fn reset(self) {
        self.offset.set(0.);
        self.horizontal.set(0.);
        self.generation.update(|n| *n += 1);
        self.pages.set(Pages {
            more: Some(Position::default()),
            ..Default::default()
        });
        self.busy.set(false);
        self.state.set(None);
        self.has_target.set(false);
        self.to_end.set(false);
        self.load(None);
    }
    fn load(self, old: Option<usize>) {
        if self.busy.get_untracked() {
            return;
        }
        let position = self.pages.with_untracked(|p| match old {
            None => p.more.clone(),
            Some(i) => p
                .spans
                .get(i)
                .filter(|s| s.blocks.is_none())
                .map(|s| s.position.clone()),
        });
        let Some(position) = position else {
            if old.is_none() && self.to_end.get_untracked() {
                self.to_end.set(false);
                self.list.scroll_to_end(false);
            }
            return;
        };
        self.busy.set(true);
        let run = self.log.page.id.get_untracked();
        let generation = self.generation.get_untracked();
        // The retry control vanishes as soon as loading starts.
        // Keep the request with the open result, not that button.
        self.owner.run(|| {
            spawn(async move {
                let batch = reader::read(run, self.entry, position.clone()).await;
                if generation != self.generation.get_untracked() {
                    return;
                }
                self.state.set(Some(batch.state));
                if !matches!(
                    batch.state,
                    State::Complete | State::Empty | State::Incomplete
                ) {
                    self.pages.set(Pages::default());
                    self.busy.set(false);
                    self.has_target.set(false);
                    self.to_end.set(false);
                    return;
                }
                if batch.blocks.iter().any(|b| b.stream == Stream::Target) {
                    self.has_target.set(true);
                }
                let empty = batch.blocks.is_empty();
                self.pages.update(|p| {
                    p.has_stdout |= batch.blocks.iter().any(|b| b.stream == Stream::Stdout);
                    p.has_stderr |= batch.blocks.iter().any(|b| b.stream == Stream::Stderr);
                    if let Some(i) = old {
                        p.keep(i, batch.blocks);
                    } else {
                        p.more = batch.more;
                        if !empty {
                            let i = p.spans.len();
                            p.spans.push(Span {
                                position,
                                first: p.count,
                                blocks: None,
                            });
                            p.count += batch.blocks.len();
                            p.keep(i, batch.blocks);
                        }
                    }
                });
                self.busy.set(false);
                if self.to_end.get_untracked() || empty {
                    after_answer(move || self.load(None));
                }
            })
        });
    }

    fn keyboard(self, viewport: ElementRef) {
        let focused = signal(false);
        viewport.on_focus_in(move || focused.set(true));
        viewport.on_focus_out(move || focused.set(false));
        effect(move || {
            if !focused.get() {
                return;
            }
            let options = KeyOptions {
                repeat: true,
                for_focus: true,
                ..Default::default()
            };
            on_key_with("home", options, move |_| {
                self.to_end.set(false);
                self.list.scroll_to_offset(px(0.), false);
            });
            on_key_with("end", options, move |_| {
                self.to_end.set(true);
                self.load(None)
            });
            for (key, by) in [("left", -140.), ("right", 140.)] {
                on_key_with(key, options, move |_| {
                    self.horizontal.update(|x| *x = (*x + by).max(0.))
                });
            }
            for (key, by) in [
                ("pagedown", 1.),
                ("pageup", -1.),
                ("down", 36.),
                ("up", -36.),
            ] {
                on_key_with(key, options, move |_| {
                    let by = if matches!(key, "pageup" | "pagedown") {
                        by * (self.viewport.get_untracked() - 32.).max(12.)
                    } else {
                        by
                    };
                    self.to_end.set(false);
                    self.list
                        .scroll_to_offset(px((self.offset.get_untracked() + by).max(0.)), false);
                });
            }
        });
    }

    pub fn content(self, command: bool) -> impl IntoElement {
        let count = computed(move || self.pages.with(|p| p.count));
        when(
            move || count.get() > 0,
            move || {
                let viewport = self.log.keep_visible(element_ref());
                self.keyboard(viewport);
                let visible = signal(None::<(usize, usize)>);
                // Recycled cells can each keep an old position while
                // parked. Read only the visible range and its neighbours,
                // and re-evaluate after any in-flight request finishes.
                effect(move || {
                    if self.busy.get() || self.to_end.get() {
                        return;
                    }
                    let Some((start, end)) = visible.get() else {
                        return;
                    };
                    let action = self.pages.with(|p| {
                        if p.more.is_some() && end.saturating_add(24) >= p.count {
                            return Some(None);
                        }
                        let a = p.index(start.saturating_sub(10))?;
                        let b = p.index(end.saturating_add(10))?;
                        (a..=b).find(|&i| p.spans[i].blocks.is_none()).map(Some)
                    });
                    if let Some(index) = action {
                        after_answer(move || self.load(index));
                    }
                });
                let height = computed(move || {
                    self.pages.with(|p| {
                        let mut lines = 1usize;
                        if p.more.is_some() || p.count > 12 {
                            return px(264.);
                        }
                        for i in 0..p.count {
                            let Some(b) = p.block(i) else { return px(264.) };
                            lines += usize::from(b.heading) + b.text.lines().count().max(1);
                        }
                        px((lines as f32 * 22.).clamp(72., 264.))
                    })
                });
                let both = computed(move || self.pages.with(|p| p.has_stdout && p.has_stderr));
                view()
                    .min_w(px(0.))
                    .child(when(
                        move || both.get(),
                        || {
                            inspector::body(
                                "Bruk shows both streams in the order it received them.",
                            )
                        },
                    ))
                    .child(
                        view()
                            .test_id("rp-output")
                            .element_ref(&viewport)
                            .focusable(true)
                            .focus_visible(factory_ui_common::controls::focus_ring)
                            .role(AccessibilityRole::Group)
                            .label(
                                "Saved output, use the arrow keys, Page Up, Page Down, Home or End",
                            )
                            .min_w(px(0.))
                            // Let the outer list reveal the whole focused viewport.
                            // A fixed height here can hide the last lines at End.
                            .h(move || {
                                px(height.get().0.min((self.log.height.get() - 8.).max(36.)))
                            })
                            .on_layout(move |b: &Bounds<Points>| self.viewport.set(b.size.height.0))
                            .child(
                                list(
                                    move || count.get(),
                                    move |at| {
                                        let item = computed(move || {
                                            self.pages.with(|p| p.block(at.index()))
                                        });
                                        dynamic(move || {
                                            item.get().map_or_else(
                                                || view().h(px(24.)).into_element(),
                                                |block| display(block, command, self.horizontal),
                                            )
                                        })
                                    },
                                )
                                .estimated_item_size(px(100.))
                                .test_id("rp-result-pages")
                                .flex_1()
                                .min_w(px(0.))
                                .min_h(px(0.))
                                .element_ref(&self.list)
                                .on_viewable_items_change(move |event: &ViewableItems| {
                                    visible.set(event.viewable)
                                })
                                .load_more_threshold(2.)
                                .on_scroll(move |e: &ScrollEvent| {
                                    self.offset.set(e.offset.y.0);
                                })
                                .on_load_more(move |_: &()| self.load(None)),
                            ),
                    )
            },
        )
    }
}

fn title(stream: Stream, command: bool) -> &'static str {
    match stream {
        Stream::Target if command => "Command",
        Stream::Target => "Target",
        Stream::Folder => "Folder",
        Stream::Stdout => "Standard output",
        Stream::Stderr => "Standard error",
        Stream::Result => "Output",
        Stream::Log => "Log",
        Stream::Summary => "Summary",
        Stream::Values => "Values",
        Stream::Edits => "Reported edits",
    }
}

fn display(b: Block, command: bool, horizontal: Signal<f32>) -> AnyElement {
    let mut body = view().min_w(px(0.));
    if b.heading {
        body =
            body.child(inspector::label(title(b.stream, command)).role(AccessibilityRole::Header));
    }
    let content = b.text.strip_suffix('\n').unwrap_or(&b.text);
    let line = if b.stream == Stream::Edits {
        text("").children(content.split_inclusive('\n').map(|s| {
            let span = text(s.to_owned());
            if s.starts_with('+') {
                span.text_color(palette::diff_add_text())
            } else if s.starts_with('-') {
                span.text_color(palette::diff_del_text())
            } else {
                span
            }
        }))
    } else {
        text(content.to_owned())
    };
    let line = line
        .test_id("rp-output-text")
        .selectable(true)
        .app_class("font-mono")
        .text_size(px(12.5))
        .line_height(px(18.))
        .text_color(palette::text_primary());
    if b.wide {
        let wide = element_ref();
        effect(move || wide.scroll_to(Point::new(px(horizontal.get()), px(0.)), false));
        body = body.child(
            scroll()
                .horizontal()
                .element_ref(&wide)
                .test_id("rp-wide-output")
                .child(line),
        );
    } else {
        body = body.child(line.shrink_and_wrap());
    }
    body.into_element()
}
