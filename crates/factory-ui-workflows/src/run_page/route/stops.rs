use super::*;
use chrono::{DateTime, Local};
use map::{Caption, GroupHeader, Station};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Stop(usize),
    Group(usize),
    Caption(usize),
}
#[derive(Clone, PartialEq)]
enum Item {
    Stop(Station),
    Group(GroupHeader),
    Caption(usize, Caption),
}
impl Item {
    fn key(&self) -> Key {
        match self {
            Self::Stop(s) => Key::Stop(s.id),
            Self::Group(g) => Key::Group(g.group),
            Self::Caption(i, _) => Key::Caption(*i),
        }
    }
    fn bounds(&self) -> Rect {
        match self {
            Self::Stop(s) => {
                let (a, b) = (s.circle, s.text);
                let (x, y) = (a.x.min(b.x), a.y.min(b.y));
                Rect {
                    x,
                    y,
                    w: a.right().max(b.right()) - x,
                    h: a.bottom().max(b.bottom()) - y,
                }
            }
            Self::Group(g) => g.bounds,
            Self::Caption(_, c) => c.bounds,
        }
    }
}
pub(super) fn controls(board: Board, layout: Memo<Arc<Layout>>) -> AnyElement {
    each(
        move || {
            layout.with(|l| {
                let mut rows = l
                    .stations
                    .iter()
                    .cloned()
                    .map(Item::Stop)
                    .chain(l.groups.iter().cloned().map(Item::Group))
                    .chain(
                        l.captions
                            .iter()
                            .cloned()
                            .enumerate()
                            .map(|(i, c)| Item::Caption(i, c)),
                    )
                    .collect::<Vec<_>>();
                rows.sort_by(|a, b| a.bounds().y.total_cmp(&b.bounds().y));
                rows
            })
        },
        Item::key,
        move |item, _| {
            let rect = computed(move || item.with(Item::bounds));
            match item.with_untracked(Item::key) {
                Key::Stop(id) => stop(board, id, item, rect).into_element(),
                Key::Group(k) => group(board, k, item, rect),
                Key::Caption(i) => caption(board, i, item, rect),
            }
        },
    )
}

fn caption(board: Board, i: usize, item: ReadSignal<Item>, rect: Memo<Rect>) -> AnyElement {
    let copy = computed(move || {
        item.with(|item| match item {
            Item::Caption(_, c) => c.clone(),
            _ => unreachable!(),
        })
    });
    let target = computed(move || copy.with(|c| c.target));
    let label = move || {
        text(move || copy.with(|c| c.text.clone()))
            .min_w(px(0.))
            .shrink_and_wrap()
            .number_of_lines(2u32)
            .text_size(px(13.5))
            .line_height(px(18.))
            .text_center()
    };
    view()
        .absolute()
        .top(move || px(rect.get().y))
        .left(move || px(rect.get().x))
        .w(move || px(rect.get().w))
        .h(move || px(rect.get().h))
        .items_center()
        .justify_center()
        .child(dynamic(move || {
            if let Some(id) = target.get() {
                let anchor = in_view(format!("route-note-{i}-{id}").as_str());
                anchor.on_focus_in(move || reveal(anchor));
                button()
                    .test_id("rp-route-jump")
                    .element_ref(&anchor)
                    .rounded(px(6.))
                    .max_w(relative(1.))
                    .role(AccessibilityRole::Link)
                    .accessibility_label(move || {
                        Some(SharedString::from(copy.with(|c| c.text.clone())))
                    })
                    .on_press(move || board.go(id))
                    .hover(|s| s.bg(palette::sidebar_hover_bg()))
                    .child(label().underline().text_color(palette::accent_text()))
                    .into_element()
            } else {
                label().text_color(palette::text_secondary()).into_element()
            }
        }))
        .into_element()
}

fn group(board: Board, k: usize, item: ReadSignal<Item>, rect: Memo<Rect>) -> AnyElement {
    let plan = board.page.route;
    let (path, foldable) = plan.with_untracked(|p| {
        let g = &p.parallel[k];
        (g.path.clone(), g.lanes.len() > 6)
    });
    let summary = move || {
        plan.with(|p| {
            p.parallel
                .get(k)
                .map(map::Parallel::summary)
                .unwrap_or_default()
        })
    };
    let open = computed(move || item.with(|i| matches!(i,Item::Group(g) if g.open)));
    let name = move || {
        if open.get() {
            "Hide lanes"
        } else {
            "Show lanes"
        }
    };
    let title = text(summary)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette::text_primary())
        .text_size(px(14.))
        .shrink_and_wrap()
        .number_of_lines(2u32)
        .text_center();
    let row = view()
        .test_id("rp-parallel")
        .absolute()
        .top(move || px(rect.get().y))
        .left(move || px(rect.get().x))
        .w(move || px(rect.get().w))
        .h(move || px(rect.get().h))
        .items_center()
        .justify_center();
    if !foldable {
        return row
            .child(title.role(AccessibilityRole::Header))
            .into_element();
    }
    let anchor = in_view(format!("lanes-{path}").as_str());
    anchor.on_focus_in(move || reveal(anchor));
    row.child(
        button()
            .test_id("rp-lanes-toggle")
            .element_ref(&anchor)
            .max_w(relative(1.))
            .items_center()
            .rounded(px(6.))
            .hover(|s| s.bg(palette::sidebar_hover_bg()))
            .expanded(move || Some(open.get()))
            .accessibility_label(move || {
                Some(SharedString::from(format!("{} · {}", name(), summary())))
            })
            .on_press(move || {
                let show = !open.get_untracked();
                let id = board.page.id.get_untracked();
                board.open.update(|paths| {
                    if show {
                        paths.insert(path.clone());
                    } else {
                        paths.remove(&path);
                    }
                });
                nav::remember(&id, |m| {
                    let key = format!("lanes:{path}");
                    if show {
                        m.folds.insert(key);
                    } else {
                        m.folds.remove(&key);
                    }
                });
                after_answer(move || {
                    anchor.focus();
                    anchor.set_accessibility_focus();
                    reveal(anchor);
                });
            })
            .child(title)
            .child(
                text(name)
                    .text_color(palette::accent_text())
                    .text_size(px(13.5))
                    .underline(),
            ),
    )
    .into_element()
}

#[derive(Clone, PartialEq)]
struct Words {
    title: String,
    status: String,
    state: State,
    note: String,
    spoken: String,
}
impl Words {
    fn at(page: Page, id: usize) -> Option<Self> {
        page.route.with(|p| {
            page.description.with(|d| {
                page.run.with(|r| {
                    let stop = p.stops.get(id)?;
                    let mark = p.progress.marks.get(id)?;
                    let v = stop.visits.last().map(|&i| &d.visits[i]);
                    let lane = stop.lanes.last().and_then(|path| {
                        p.parallel
                            .iter()
                            .flat_map(|g| &g.lanes)
                            .find(|l| l.path == *path)
                    });
                    let title = match lane {
                        Some(l) if !l.name.is_empty() && l.name != stop.title => {
                            format!("{} · {}", l.name, stop.title)
                        }
                        _ => stop.title.clone(),
                    };
                    let state = mark.state;
                    let status = if mark.ended_here {
                        format!("{} · Ended here", state.text())
                    } else {
                        state.text().into()
                    };
                    let when = v
                        .and_then(|v| v.record(r))
                        .and_then(|t| t.started_ms)
                        .and_then(DateTime::from_timestamp_millis)
                        .map(|t| t.with_timezone(&Local).format("%b %-d, %H:%M").to_string());
                    let actor = v.and_then(|v| v.actor.as_deref());
                    let duration = stop
                        .visits
                        .iter()
                        .map(|&i| &d.visits[i])
                        .filter(|v| v.status != factory_workflows::RunStepStatus::Skipped)
                        .try_fold(0u64, |n, v| n.checked_add(v.record(r)?.duration_ms?));
                    let note = if lane.is_some_and(|l| l.canceled) {
                        "Canceled after another lane succeeded".into()
                    } else if state == State::Skipped && mark.visits > 0 {
                        format!(
                            "{} earlier {}",
                            mark.visits,
                            if mark.visits == 1 { "visit" } else { "visits" }
                        )
                    } else if mark.visits > 1 {
                        format!(
                            "{} tries{}",
                            mark.visits,
                            duration
                                .map(|n| format!(" · {} total", inspector::duration(n)))
                                .unwrap_or_default()
                        )
                    } else if let Some(t) = duration.filter(|_| mark.visits == 1) {
                        format!("Took {}", inspector::duration(t))
                    } else if let Some(time) = v
                        .filter(|v| v.record(r).is_none())
                        .and_then(|v| r.steps.get(v.row)?.duration.as_deref())
                        .filter(|text| !text.trim().is_empty())
                    {
                        format!("Took {time}")
                    } else if let Some(actor) = actor {
                        actor.to_string()
                    } else if mark.visits == 0 {
                        p.connections
                            .iter()
                            .find(|c| c.retry.is_none() && c.to == Destination::Stop(id))
                            .and_then(|c| p.condition(c))
                            .unwrap_or_default()
                            .to_string()
                    } else {
                        String::new()
                    };
                    let mut spoken = vec![title.clone(), status.clone()];
                    if !note.is_empty() {
                        spoken.push(note.clone())
                    }
                    if let Some(name) = actor
                        && name != note
                    {
                        spoken.push(name.to_string())
                    }
                    if let Some(start) = when {
                        spoken.push(format!("Started {start}"))
                    }
                    Some(Self {
                        title,
                        status,
                        state,
                        note,
                        spoken: spoken.join(". "),
                    })
                })
            })
        })
    }
}
pub(super) fn tone(state: State) -> palette::Color {
    match state {
        State::Done => palette::success_text(),
        State::Now => palette::accent_text(),
        State::Held | State::NeedsYou => palette::warning_text(),
        State::Failed | State::TimedOut => palette::destructive_text(),
        _ => palette::text_secondary(),
    }
}
fn icon(state: State) -> AnyElement {
    let color = tone(state);
    match state {
        State::Done => icons::check(color).into_element(),
        State::Now => icons::status_running(color).into_element(),
        State::NeedsYou => icons::shield_approval(color).into_element(),
        State::Failed | State::TimedOut => icons::alert_circle(color).into_element(),
        State::Held => icons::pause(color).into_element(),
        State::Stopped => icons::stop_square(color).into_element(),
        State::Skipped => text("–")
            .font_weight(FontWeight::BOLD)
            .text_size(px(20.))
            .text_color(color)
            .into_element(),
        State::Unknown => text("?")
            .font_weight(FontWeight::BOLD)
            .text_size(px(16.))
            .text_color(color)
            .into_element(),
        State::Future => icons::status_queued(color).into_element(),
    }
}
fn stop(board: Board, id: usize, item: ReadSignal<Item>, rect: Memo<Rect>) -> impl IntoElement {
    let page = board.page;
    let anchor = in_view(format!("route-stop-{id}").as_str());
    anchor.on_focus_in(move || {
        board.pin(id);
        board.focused.set(Some(id));
        reveal(anchor);
    });
    anchor.on_focus_out(move || {
        if board.focused.get_untracked() == Some(id) {
            board.focused.set(None);
        }
    });
    let selected = computed(move || board.selected.get() == Some(id));
    let words = computed(move || Words::at(page, id));
    let state = computed(move || words.with(|w| w.as_ref().map_or(State::Unknown, |w| w.state)));
    let tone = move || tone(state.get());
    let station = computed(move || {
        item.with(|item| match item {
            Item::Stop(s) => s.clone(),
            _ => unreachable!(),
        })
    });
    // Only focus an explicit jump. Following a run reveals without
    // stealing the keyboard from a question or the inspector.
    let follow = computed(move || {
        !board.reading.get() && board.selected.get().is_none() && board.active.get() == Some(id)
    });
    effect(move || {
        if board.jump.get() == Some(id) {
            after_answer(move || {
                if board.jump.get_untracked() == Some(id) && anchor.node().is_some() {
                    board.jump.set(None);
                    // A user-selected destination takes focus. Following
                    // alone must not pin a part as if it were selected.
                    if selected.get_untracked() {
                        anchor.focus();
                        anchor.set_accessibility_focus();
                    }
                    reveal(anchor);
                }
            });
        }
    });
    effect(move || {
        rect.get();
        let target = selected.get()
            || (follow.get()
                && board.focused.get_untracked().is_none()
                && board.heading.get_untracked().is_none());
        if target || board.focused.get_untracked() == Some(id) {
            after_answer(move || {
                if anchor.node().is_some() && !board.reading.get_untracked() {
                    reveal(anchor);
                }
            });
        }
    });
    let at = move || station.with(|s| s.circle);
    let label = move || station.with(|s| s.text);
    button()
        .test_id(&format!("rp-route-stop-{id}"))
        .element_ref(&anchor)
        .absolute()
        .top(move || px(rect.get().y))
        .left(move || px(rect.get().x))
        .w(move || px(rect.get().w))
        .h(move || px(rect.get().h))
        .rounded(px(8.))
        .selected(move || selected.get())
        .accessibility_label(move || {
            words.with(|w| {
                let words = w.as_ref()?;
                page.route.with(|plan| {
                    let total = plan.stops.len();
                    Some(SharedString::from(format!(
                        "Stop {} of {total}. {}",
                        id + 1,
                        words.spoken
                    )))
                })
            })
        })
        .on_press(move || nav::inspect(board.target(id)))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .child(
            view()
                .absolute()
                .top(move || px(at().y - rect.get().y - 5.))
                .left(move || px(at().x - rect.get().x - 5.))
                .w(move || px(at().w + 10.))
                .h(move || px(at().h + 10.))
                .rounded_full()
                .border_2()
                .border_color(palette::focus_ring())
                .bg(palette::subtle_surface_bg())
                .opacity(move || if selected.get() { 1_f32 } else { 0_f32 })
                .accessibility_elements_hidden(true),
        )
        .child(
            view()
                .absolute()
                .test_id("rp-route-marker")
                .top(move || px(at().y - rect.get().y))
                .left(move || px(at().x - rect.get().x))
                .w(move || px(at().w))
                .h(move || px(at().h))
                .rounded_full()
                .items_center()
                .justify_center()
                .bg(palette::card_bg())
                .border_2()
                .border_color(tone)
                .accessibility_elements_hidden(true)
                .child(dynamic(move || icon(state.get()))),
        )
        .child(
            view()
                .absolute()
                .top(move || px(label().y - rect.get().y))
                .left(move || px(label().x - rect.get().x))
                .w(move || px(label().w))
                .h(move || px(label().h))
                .justify_center()
                .min_w(px(0.))
                .accessibility_elements_hidden(true)
                .child(
                    text(move || {
                        words.with(|w| w.as_ref().map(|w| w.title.clone()).unwrap_or_default())
                    })
                    .text_center()
                    .text_size(px(15.))
                    .line_height(px(19.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary())
                    .number_of_lines(2u32)
                    .shrink_and_wrap(),
                )
                .child(
                    text(move || {
                        words.with(|w| w.as_ref().map(|w| w.status.clone()).unwrap_or_default())
                    })
                    .text_center()
                    .text_size(px(13.5))
                    .line_height(px(18.))
                    .text_color(tone)
                    .font_weight(FontWeight::SEMIBOLD)
                    .shrink_and_truncate(),
                )
                .child(
                    text(move || {
                        words.with(|w| w.as_ref().map(|w| w.note.clone()).unwrap_or_default())
                    })
                    .text_center()
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .text_color(palette::text_secondary())
                    .shrink_and_truncate(),
                ),
        )
}
