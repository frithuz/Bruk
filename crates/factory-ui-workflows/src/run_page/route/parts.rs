//! The operator's explicit choices outlive changes to the current stop.
//! Unvisited parts follow the live state until the reader interacts.
use super::*;

#[derive(Clone, PartialEq)]
struct Header {
    state: State,
    text: String,
    active: bool,
}
fn header(board: Board, name: &str) -> Header {
    let page = board.page;
    let history = page
        .description
        .with(|d| page.run.with(|v| d.part_history(v, name)));
    page.route.with(|p| {
        let ids = p
            .stops
            .iter()
            .enumerate()
            .filter_map(|(i, s)| (s.part.as_deref() == Some(name)).then_some(i));
        let mut live = vec![];
        let mut count = 0;
        let mut latest = None;
        let mut bypassed = true;
        for id in ids {
            count += 1;
            let mark = &p.progress.marks[id];
            bypassed &= mark.state == State::Skipped;
            if matches!(mark.state, State::NeedsYou | State::Now | State::Held) {
                live.push((mark.state, &p.stops[id].title));
            }
            if let Some(&at) = p.stops[id].visits.last()
                && latest.is_none_or(|(i, _)| at > i)
            {
                latest = Some((at, mark.state));
            }
        }
        let active = !live.is_empty();
        let (state, text) = if active {
            live.sort_by_key(|(s, _)| match s {
                State::NeedsYou => 0,
                State::Now => 1,
                _ => 2,
            });
            let (state, title) = live[0];
            let rest = if live.len() > 1 {
                format!(" and {} more", live.len() - 1)
            } else {
                String::new()
            };
            let line = match history {
                None => format!("{title}{rest}"),
                Some(hist) => format!("{title}{rest} · {hist}"),
            };
            (state, line)
        } else {
            let state = if bypassed {
                State::Skipped
            } else if let Some((_, s)) = latest {
                s
            } else if page.run.with(|v| v.execution_state.is_terminal()) {
                State::Unknown
            } else {
                State::Future
            };
            (
                state,
                history.unwrap_or_else(|| {
                    format!("{count} {}", if count == 1 { "step" } else { "steps" })
                }),
            )
        };
        Header {
            state,
            text,
            active,
        }
    })
}
impl Board {
    fn change(self, update: impl FnOnce(&mut nav::RouteParts)) {
        let mut parts = self.parts.get_untracked();
        update(&mut parts);
        if self.parts.with_untracked(|p| p != &parts) {
            nav::remember(&self.page.id.get_untracked(), |m| m.parts = parts.clone());
            self.parts.set(parts);
        }
    }
    fn part(self, id: usize) -> Option<String> {
        self.page
            .route
            .with_untracked(|p| p.stops.get(id)?.part.clone())
    }
    pub(super) fn pin(self, id: usize) {
        if let Some(part) = self.part(id) {
            self.change(|p| {
                p.choices.insert(part, true);
            });
        }
    }
    pub(super) fn watch_selection(self) {
        effect(move || {
            let selected = self.page.selection.get();
            let stop = self.selected.get();
            if self.parts.with_untracked(|p| p.selection == selected) {
                return;
            }
            if let Some(id) = stop {
                self.pin(id);
                self.read(false);
            }
            self.change(|p| p.selection = selected);
        });
    }
    fn follow(self, reset: bool) {
        self.read(false);
        if reset {
            self.change(|p| *p = nav::RouteParts::default());
        }
        nav::select(None);
        if let Some(id) = self.active.get_untracked() {
            if let Some(name) = self.part(id) {
                self.change(|p| {
                    p.choices.remove(&name);
                });
            }
            self.jump.set(Some(id));
        }
    }
}
pub(super) fn panel(board: Board) -> View {
    let parts = computed(move || {
        board.page.route.with(|p| {
            p.parts()
                .into_iter()
                .map(|name| name.map(str::to_owned))
                .collect::<Vec<_>>()
        })
    });
    let named = computed(move || parts.with(|parts| parts.iter().any(Option::is_some)));
    view()
        .min_w(px(0.))
        .gap(px(10.))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap(px(12.))
                .items_center()
                .child(
                    inspector::label("Route map")
                        .role(AccessibilityRole::Header)
                        .test_id("rp-route-heading"),
                )
                .child(
                    inspector::link("Follow current work", move || board.follow(false))
                        .test_id("rp-route-follow")
                        .disabled(move || board.active.get().is_none()),
                )
                .child(when(
                    move || named.get(),
                    move || {
                        view()
                            .flex_row()
                            .flex_wrap()
                            .min_w(px(0.))
                            .gap(px(12.))
                            .child(
                                inspector::link("Show every stop", move || {
                                    board.change(|p| {
                                        p.choices.clear();
                                        p.every = true
                                    })
                                })
                                .test_id("rp-all-parts"),
                            )
                            .child(
                                inspector::link("Show only the current part", move || {
                                    board.follow(true)
                                })
                                .test_id("rp-current-part"),
                            )
                    },
                )),
        )
        .child(when(
            move || parts.with(Vec::is_empty),
            || inspector::body("No route recorded yet."),
        ))
        .child(
            view()
                .min_w(px(0.))
                .child(when(
                    move || named.get(),
                    || {
                        view()
                            .absolute()
                            .top(px(0.))
                            .bottom(px(0.))
                            .left(px(9.))
                            .w(px(3.))
                            .bg(palette::text_secondary())
                            .accessibility_elements_hidden(true)
                            .pointer_events(nsh_core::PointerEvents::None)
                    },
                ))
                .child(
                    view()
                        .min_w(px(0.))
                        .ml(move || px(if named.get() { 30. } else { 0. }))
                        .on_layout(move |b: &Bounds<Points>| {
                            if let Some(anchor) = board.heading.get_untracked() {
                                after_answer(move || reveal(anchor));
                            }
                            let width = b.size.width.0.floor() as i32;
                            if width > 0 && board.width.get_untracked() != width {
                                board.width.set(width);
                            }
                        })
                        .child(each(
                            move || parts.get(),
                            |p: &Option<String>| p.clone(),
                            move |p, _| match p.get_untracked() {
                                None => section(board, None).into_element(),
                                Some(name) => part(board, name).into_element(),
                            },
                        )),
                ),
        )
}

fn part(board: Board, name: String) -> View {
    let part_name = name.clone();
    let details = computed(move || header(board, &part_name));
    let current = computed(move || {
        let id = board.active.get()?;
        board.page.route.with(|p| p.stops.get(id)?.part.clone())
    });
    let key = name.clone();
    let open = computed(move || {
        board.parts.with(|p| {
            p.choices.get(&key).copied().unwrap_or_else(|| {
                p.every
                    || details.with(|h| h.active)
                    || current.with(|part| part.as_ref() == Some(&key))
            })
        })
    });
    let mark = move || details.with(|h| stops::tone(h.state));
    let label = move || {
        if open.get() {
            "Hide stops"
        } else {
            "Show stops"
        }
    };
    let anchor = in_view(format!("part-{name}").as_str());
    let pin = name.clone();
    anchor.on_focus_in(move || {
        board.heading.set(Some(anchor));
        if open.get_untracked() {
            board.change(|p| {
                p.choices.insert(pin.clone(), true);
            });
        }
        reveal(anchor);
    });
    anchor.on_focus_out(move || board.heading.set(None));
    let description = name.clone();
    let toggle = name.clone();
    let key = name.clone();
    let control = button()
        .test_id("rp-part-toggle")
        .element_ref(&anchor)
        .rounded(px(6.))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .expanded(move || Some(open.get()))
        .accessibility_label(move || {
            Some(SharedString::from(format!("{} in {description}", label())))
        })
        .on_press(move || {
            let next = !open.get_untracked();
            board.change(|p| {
                p.choices.insert(toggle.clone(), next);
            });
            after_answer(move || {
                anchor.focus();
                anchor.set_accessibility_focus();
                reveal(anchor);
            });
        })
        .px(px(4.))
        .py(px(6.))
        .child(
            text(label)
                .text_size(px(14.))
                .text_color(palette::accent_text())
                .underline(),
        );
    view()
        .test_id("rp-route-part")
        .min_w(px(0.))
        .py(px(7.))
        .gap(px(8.))
        .child(
            view()
                .absolute()
                .left(px(-29.))
                .top(px(13.))
                .w(px(19.))
                .h(px(19.))
                .rounded_full()
                .bg(palette::canvas_bg())
                .border_2()
                .border_color(mark)
                .accessibility_elements_hidden(true),
        )
        .child(
            view()
                .min_w(px(0.))
                .flex_row()
                .flex_wrap()
                .gap(px(10.))
                .items_center()
                .child(
                    view()
                        .min_w(px(0.))
                        .flex_grow(1_f32)
                        .flex_shrink(1_f32)
                        .gap(px(3.))
                        .child(
                            text(move || details.with(|h| format!("{key} · {}", h.state.text())))
                                .shrink_and_wrap()
                                .role(AccessibilityRole::Header)
                                .test_id("rp-part-name")
                                .text_size(px(16.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(move || details.with(|h| h.text.clone()))
                                .shrink_and_wrap()
                                .text_size(px(14.))
                                .text_color(palette::text_secondary()),
                        ),
                )
                .child(control),
        )
        .child(when(
            move || open.get(),
            move || section(board, Some(name.clone())),
        ))
}
