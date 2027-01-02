//! Entry IDs and saved initial sequence numbers keep a changing
//! transcript readable while parallel tries are producing output.
use super::*;
use factory_workflows::run_description::{EntryKey, VisitId};
use line::{Line, stamp};
pub(super) use rows::Row;

pub(super) mod children;
mod filters;
mod find;
mod line;
mod output;
mod rows;

// Unfiltered order is determined only by the address index, not
// by previews, timestamps on replacements or the current screen.
pub(super) fn index(description: Memo<Arc<Description>>) -> Memo<Arc<Vec<Row>>> {
    computed(move || {
        description.with(|d| {
            nav::Active
                .with_untracked(|r| Arc::new(rows::build(r, d, &[], &nav::Filters::default())))
        })
    })
}

/// Flattening a new child message can shift every subsequent entry
/// in the description. Keep the control keyed to the entry and only
/// update its address, even if its visual position stays the same.
type Address = Memo<Option<usize>>;

#[derive(Clone, Copy)]
struct Log {
    page: Page,
    rows: Memo<Arc<Vec<Row>>>,
    filters: Memo<nav::Filters>,
    visible: Memo<usize>,
    list: ElementRef,
    height: Signal<f32>,
    pending: Signal<Option<EntryKey>>,
    expanded: Signal<std::collections::BTreeSet<EntryKey>>,
}

impl Log {
    fn new(page: Page) -> Self {
        let files = signal(Vec::new());
        let unavailable = signal(None);
        let fetch = signal(0u64);
        effect(move || {
            let revision = store::artifacts::revision();
            let id = page.id.get();
            fetch.set(revision);
            spawn(async move {
                let result = store::artifacts::activity_files(id).await;
                if fetch.get_untracked() != revision {
                    return;
                }
                match result {
                    Ok(items) => {
                        files.set(items);
                        unavailable.set(None);
                    }
                    Err(message) => unavailable.set(Some(message)),
                }
            });
        });
        let filters = computed(nav::filters);
        let rows = computed(move || {
            files.with(|f| {
                filters.with(|criteria| {
                    if f.is_empty() && criteria == &nav::Filters::default() {
                        return page.activity.get();
                    }
                    page.description.with(|d| {
                        let build =
                            |r: &WorkflowRunViewData| Arc::new(rows::build(r, d, f, criteria));
                        if criteria == &nav::Filters::default() {
                            page.run.with_untracked(build)
                        } else {
                            page.run.with(build)
                        }
                    })
                })
            })
        });
        effect(move || {
            if let Some(error) = unavailable.get() {
                store::set_status_message(error)
            }
        });
        let id = page.id.get_untracked();
        let (revision, returning, _) = nav::arrival();
        let mut reading = nav::recall(&id, |m| m.reading.clone());
        let fresh = !returning && reading.revision != revision;
        let pending = match page.screen.get_untracked() {
            Screen::Activity(Activity::Entry(key)) if fresh => Some(key),
            _ => None,
        };
        if fresh {
            reading.top = None;
        }
        reading.revision = revision;
        if let Some(key) = &pending {
            reading.expanded.insert(key.clone());
        }
        let expanded = reading.expanded.clone();
        nav::remember(&id, |m| m.reading = reading);
        Self {
            pending: signal(pending),
            page,
            rows,
            filters,
            visible: computed(move || {
                rows.with(|items| items.iter().filter(|r| matches!(r, Row::Entry(_))).count())
            }),
            list: element_ref(),
            height: signal(264.),
            expanded: signal(expanded),
        }
    }
    // Native reveal handles scroll views. A virtual list manages its
    // own offsets, including when a child gains focus inside a tall row.
    fn keep_visible(self, anchor: ElementRef) -> ElementRef {
        let focused = signal(false);
        anchor.on_focus_in(move || focused.set(true));
        anchor.on_focus_out(move || focused.set(false));
        effect(move || {
            if !focused.get() {
                return;
            }
            self.height.get();
            spawn(async move {
                let child = anchor.measure();
                let list = self.list.measure();
                let at = self.list.measure_scroll_position();
                let (Some(child), Some(list), Some(at)) = (child.await, list.await, at.await)
                else {
                    return;
                };
                let start = child.page.y - list.page.y;
                let delta = nsh_core::scroll::reveal_delta(
                    start,
                    start + child.frame.size.height,
                    list.frame.size.height,
                );
                if focused.get_untracked() && delta.0.abs() >= 1. {
                    self.list.scroll_to_index(
                        at.index,
                        Percentage(0.),
                        px(-at.offset.0 - delta.0),
                        false,
                    );
                }
            });
        });
        anchor
    }

    fn keyboard(self, anchor: ElementRef, entry: Option<Address>) {
        use nsh_core::element::{KeyOptions, on_key_with};
        let active = signal(false);
        anchor.on_focus_in(move || active.set(true));
        anchor.on_focus_out(move || active.set(false));
        effect(move || {
            if !active.get() {
                return;
            }
            for key in ["up", "down", "home", "end", "pageup", "pagedown"] {
                on_key_with(
                    key,
                    KeyOptions {
                        repeat: true,
                        for_focus: true,
                        ..Default::default()
                    },
                    move |_| self.seek(entry.and_then(|at| at.get_untracked()), key),
                );
            }
        });
    }

    fn seek(self, entry: Option<usize>, key: &str) {
        // Work from the filtered index. The next item does not have
        // to exist as a native view until the list scrolls there.
        let next = self.rows.with_untracked(|rows| {
            let at = entry.and_then(|e| rows.iter().position(|r| *r == Row::Entry(e)));
            let mut entries = rows.iter().enumerate().filter_map(|(i, r)| match r {
                Row::Entry(n) => Some((i, *n)),
                _ => None,
            });
            match (key, at) {
                ("end", _) | ("up", None) => entries.next_back(),
                ("home", _) | (_, None) => entries.next(),
                ("up" | "pageup", Some(i)) => {
                    let step = if key == "up" { 1 } else { 8 };
                    entries.rev().filter(|(at, _)| *at < i).take(step).last()
                }
                (_, Some(i)) => {
                    let step = if key == "down" { 1 } else { 8 };
                    entries.filter(|(at, _)| *at > i).take(step).last()
                }
            }
        });
        if let Some((i, n)) = next
            && let Some(key) = self
                .page
                .description
                .with_untracked(|d| d.entries.get(n).map(|e| e.key.clone()))
        {
            self.pending.set(Some(key));
            self.list
                .scroll_to_index(i as u32, Percentage(0.45), px(0.), false);
        }
    }
    fn position(self, key: &nav::ActivityRow) -> Option<usize> {
        self.page.description.with_untracked(|d| {
            self.rows
                .with_untracked(|rows| rows.iter().position(|row| row.key(d).as_ref() == Some(key)))
        })
    }
    fn save_scroll(self) {
        let anchor = self.list;
        let id = self.page.id.get_untracked();
        let revision = nav::arrival().0;
        nsh_core::element::watch_scroll(
            move || anchor.node(),
            move |_| {
                let id = id.clone();
                spawn(async move {
                    if let Some(at) = anchor.measure_scroll_position().await
                        && nav::arrival().0 == revision
                        && let Some(key) = self.page.description.with_untracked(|d| {
                            self.rows
                                .with_untracked(|rows| rows.get(at.index as usize)?.key(d))
                        })
                    {
                        nav::remember(&id, |m| m.reading.top = Some((key, at.offset)));
                    }
                });
            },
        );
    }
    fn row(self, position: usize) -> Option<Row> {
        self.rows.with(|rows| rows.get(position).cloned())
    }
    // A new call in an earlier parallel group can be a long way
    // from the bottom of the list. Upcoming rows have no clock.
    fn newest(self) -> Option<usize> {
        self.rows.with(|rows| {
            self.page.description.with(|d| {
                let mut latest = None;
                let mut order = None;
                for (i, row) in rows.iter().enumerate() {
                    let Row::Entry(entry) = row else { continue };
                    let at = d.entries.get(*entry)?.initial;
                    if at.is_none() || at >= order {
                        order = at;
                        latest = Some(i);
                    }
                }
                latest
            })
        })
    }
    fn show_newest(self) {
        if let Some(i) = self.newest() {
            self.list
                .scroll_to_index(i as u32, Percentage(0.65), px(0.), false);
        } else {
            self.list.scroll_to_end(false);
        }
    }
    fn render(self, row: Row, address: Address) -> AnyElement {
        let page = self.page;
        match row {
            Row::Entry(_) => entry(self, address).into_element(),
            Row::Heading(i) => dynamic(move || {
                page.description.with(|d| {
                    page.run.with(|r| {
                        let Some(v) = d.visits.get(i) else {
                            return view().into_element();
                        };
                        let mut facts = Vec::new();
                        facts.extend(v.actor.clone());
                        if let Some(t) = v.record(r) {
                            facts.extend(t.started_ms.and_then(stamp));
                            if let Some(ms) = t.duration_ms {
                                facts.push(format!("took {}", inspector::duration(ms)));
                            }
                        } else if let Some(s) = r.steps.get(v.row) {
                            facts.extend(s.duration.clone());
                        }
                        let head = heading(
                            format!("{}, {}", v.title, v.occurrence().to_lowercase()),
                            facts.join(" · "),
                            v.label(),
                        );
                        let answer = r
                            .steps
                            .get(v.row)
                            .and_then(|s| s.gate_id.as_ref())
                            .and_then(|id| r.facts.queued_reviews.get(id));
                        let Some(answer) = answer else {
                            return head.into_element();
                        };
                        let (choice, note) = match answer {
                            factory_workflows::GateAnswer::Approve { note } => ("Approve", note),
                            factory_workflows::GateAnswer::RequestChanges { note } => {
                                ("Request changes", note)
                            }
                            factory_workflows::GateAnswer::Choice { id, note } => {
                                (id.as_str(), note)
                            }
                        };
                        view()
                            .min_w(px(0.))
                            .child(head)
                            .child(
                                view()
                                    .p(px(14.))
                                    .gap(px(5.))
                                    .test_id("rp-saved-review")
                                    .child(inspector::label("Saved for resume"))
                                    .child(inspector::body(choice))
                                    .child(
                                        note.as_ref()
                                            .map(|n| inspector::body(n.clone()).selectable(true)),
                                    ),
                            )
                            .into_element()
                    })
                })
            })
            .into_element(),
            Row::Unassigned(row) => dynamic(move || {
                page.run.with(|r| {
                    let name = r
                        .steps
                        .get(row)
                        .map_or_else(|| format!("Step {}", row + 1), |s| s.title.clone());
                    heading(name, "Try not recorded".to_owned(), "")
                })
            })
            .into_element(),
            Row::Files(attempt) => files(page, attempt).into_element(),
            Row::Future => heading("Still to come".to_owned(), String::new(), "").into_element(),
            Row::Next(i) => dynamic(move || {
                page.description.with(|d| {
                    let Some(next) = d.upcoming.steps.get(i) else {
                        return view().into_element();
                    };
                    let who = match next.src.as_str() {
                        "bruk.gate" => "You",
                        "bruk.shell" => "Machine",
                        "bruk.agent" => "Agent",
                        s if s.starts_with("bruk.") => "Bruk",
                        _ => "Module",
                    };
                    let mut reasons = next.conditions.clone();
                    reasons.extend(next.after_join.clone());
                    if !next.required && reasons.is_empty() {
                        reasons.push("Possible step".into());
                    }
                    view()
                        .test_id("rp-still-to-come")
                        .mx(px(16.))
                        .py(px(9.))
                        .gap(px(9.))
                        .min_w(px(0.))
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .child(inspector::label(next.title.clone()))
                        .child(inspector::body(who))
                        .child(inspector::body(reasons.join(" · ")))
                        .into_element()
                })
            })
            .into_element(),
        }
    }
}

fn heading(name: String, detail: String, status: &'static str) -> impl IntoElement {
    let label = [name.as_str(), &detail, status]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    view()
        .role(AccessibilityRole::Header)
        .label(label)
        .test_id("rp-log-heading")
        .mx(px(14.))
        .pt(px(14.))
        .pb(px(8.))
        .min_w(px(0.))
        .border_b_1()
        .border_color(palette::divider_color())
        .child(
            view()
                .accessibility_elements_hidden(true)
                .flex_row()
                .flex_wrap()
                .gap(px(9.))
                .items_center()
                .child(
                    text(name)
                        .shrink_and_wrap()
                        .text_size(px(15.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(palette::text_primary()),
                )
                .child(inspector::body(detail))
                .child(view().flex_grow(1.))
                .child(inspector::label(status)),
        )
}

fn files(page: Page, attempt: String) -> impl IntoElement {
    let open = signal(false);
    view()
        .mx(px(16.))
        .child(
            inspector::link("Local files", move || open.set(!open.get()))
                .expanded(move || Some(open.get()))
                .test_id("rp-log-files"),
        )
        .child(when(
            move || open.get(),
            move || {
                factory_ui_common::artifacts::panel(
                    store::artifacts::Source::Visit {
                        run: page.id.get_untracked(),
                        attempt: attempt.clone(),
                    },
                    signal(false),
                )
            },
        ))
}

fn entry(log: Log, i: Address) -> impl IntoElement {
    let page = log.page;
    let key = computed(move || {
        page.description
            .with(|d| d.entries.get(i.get()?).map(|e| e.key.clone()))
    });
    let open = computed(move || {
        key.with(|key| {
            key.as_ref()
                .is_some_and(|key| log.expanded.with(|set| set.contains(key)))
        })
    });
    let line = computed(move || {
        page.description
            .with(|d| page.run.with(|r| Line::new(r, d.entries.get(i.get()?)?)))
            .unwrap_or_default()
    });
    let hit = computed(move || {
        log.filters.with(|f| {
            page.description.with(|d| {
                page.run.with(|r| {
                    line.with(|l| {
                        find::Hit::new(d.entries.get(i.get()?)?.get(r)?, &l.owner, &f.query)
                    })
                })
            })
        })
    });
    let anchor = key
        .get_untracked()
        .map_or_else(element_ref, |key| in_view(nav::Focus::Entry(key)));
    log.keep_visible(anchor);
    log.keyboard(anchor, Some(i));
    effect(move || {
        let Some(to) = log.pending.get() else { return };
        if key.get().as_ref() != Some(&to) {
            return;
        }
        after_answer(move || {
            if log.pending.get_untracked() == Some(to.clone()) && key.get_untracked() == Some(to) {
                anchor.focus();
                anchor.set_accessibility_focus();
                log.pending.set(None);
            }
        });
    });
    let control = button()
        .element_ref(&anchor)
        .expanded(move || Some(open.get()))
        .test_id("rp-log-entry")
        .accessibility_label(move || {
            let mut label = line.with(Line::sentence);
            if let Some(found) = hit.get() {
                label.push_str(&format!(
                    ", match — {}{}{}",
                    found.before, found.value, found.after
                ));
            }
            Some(SharedString::from(label))
        })
        .on_press(move || {
            if let Some(key) = key.get() {
                log.expanded.update(|expanded| {
                    if !expanded.remove(&key) {
                        expanded.insert(key);
                    }
                    nav::remember(&page.id.get_untracked(), |m| {
                        m.reading.expanded.clone_from(expanded)
                    });
                });
            }
        })
        .min_w(px(0.))
        .mx(px(14.))
        .px(px(6.))
        .py(px(10.))
        .min_h(px(42.))
        .border_b_1()
        .border_color(palette::divider_color())
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .child(
            view()
                .min_w(px(0.))
                .gap(px(4.))
                .ml(px(line.with_untracked(|l| l.depth.min(3) as f32 * 12.)))
                .accessibility_elements_hidden(true)
                .child(when(
                    move || line.with(|l| !l.owner.is_empty()),
                    move || {
                        text(move || line.with(|l| l.owner.clone()))
                            .shrink_and_wrap()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_secondary())
                    },
                ))
                .child(
                    view()
                        .min_w(px(0.))
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.))
                        .items_center()
                        .child(
                            text(move || line.with(|l| l.time.clone()))
                                .test_id("rp-entry-time")
                                .tabular_nums()
                                .min_w(px(66.))
                                .flex_shrink_0()
                                .text_size(px(13.))
                                .text_color(palette::text_secondary()),
                        )
                        .child(
                            text(move || line.with(|l| l.verb))
                                .min_w(px(67.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(13.))
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            view()
                                .min_w(px(0.))
                                .flex_grow(1.)
                                .flex_shrink(1.)
                                .basis(px(115.))
                                .child(
                                    text(move || line.with(|l| l.target.clone()))
                                        .shrink_and_truncate_middle()
                                        .text_size(px(13.5))
                                        .text_color(palette::text_primary()),
                                ),
                        )
                        .child(
                            text(move || line.with(|l| l.status.clone()))
                                .shrink_and_wrap()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(px(13.))
                                .text_color(move || {
                                    if line.with(|l| l.error) {
                                        palette::destructive_text()
                                    } else {
                                        palette::text_secondary()
                                    }
                                }),
                        )
                        .child(dynamic(move || line.with(|l| l.since).map(latest::elapsed)))
                        .child(dynamic(move || {
                            if open.get() {
                                icons::chevron_down(palette::text_secondary())
                            } else {
                                icons::chevron_right(palette::text_secondary())
                            }
                        })),
                )
                .child(dynamic(move || hit.get().map(find::Hit::render)))
                .child(when(
                    move || line.with(|l| !l.note.is_empty()),
                    move || {
                        text(move || line.with(|l| l.note.clone()))
                            .shrink_and_wrap()
                            .text_size(px(13.))
                            .text_color(palette::warning_text())
                    },
                )),
        );
    view().min_w(px(0.)).child(control).child(when(
        move || open.get(),
        move || output::details(log, i, key),
    ))
}

pub(super) fn panel(page: Page) -> impl IntoElement {
    let log = Log::new(page);
    nsh_core::element::on_key_with(
        "escape",
        nsh_core::element::KeyOptions {
            when: nsh_core::keymap::When::NotEditing,
            ..Default::default()
        },
        |_| nav::back(),
    );
    let list_ref = log.list;
    let (_, returning, restore) = nav::arrival();
    let heading = focus("log-heading");
    log.keyboard(heading, None);
    let previous_position = nav::recall(&page.id.get_untracked(), |m| m.reading.top.clone())
        .and_then(|(key, offset)| log.position(&key).map(|i| (i, offset)));
    let visit = match page.screen.get_untracked() {
        Screen::Activity(Activity::Visit(id)) if !returning => {
            log.position(&nav::ActivityRow::Visit(id))
        }
        _ => None,
    };
    let target = log.pending.get_untracked().map(nav::ActivityRow::Entry);
    let index = target.as_ref().and_then(|key| log.position(key));
    let missing = target.is_some() && index.is_none();
    if index.is_none() && restore.is_none() {
        after_answer(move || {
            heading.focus();
            heading.set_accessibility_focus();
        });
    }
    log.save_scroll();
    let reading = signal(false);
    list_ref.on_focus_in(move || reading.set(true));
    list_ref.on_focus_out(move || reading.set(false));
    // A completion can drop the focused row from a live filter.
    // Return to the list heading so arrows still reach the results.
    effect(move || {
        if log.filters.get() == nav::Filters::default() {
            return;
        }
        log.rows.with(|_| ());
        if reading.get_untracked()
            && log.pending.with_untracked(Option::is_none)
            && let Some(nav::Focus::Entry(key)) =
                nav::recall(&page.id.get_untracked(), |m| m.reading.focus.clone())
            && log.position(&nav::ActivityRow::Entry(key)).is_none()
        {
            nav::request_focus(nav::Focus::from("log-heading"));
        }
    });
    let following = signal(true);
    let more = signal(false);
    let newest = computed(move || log.newest());
    let count = log.visible;
    let seen = signal(count.get_untracked());
    let previous = signal(log.filters.get_untracked());
    effect(move || {
        let n = count.get();
        let old = seen.get_untracked();
        seen.set(n);
        let filters = log.filters.get();
        if filters != previous.get_untracked() {
            more.set(false);
            if filters == nav::Filters::default() {
                after_answer(move || log.show_newest());
            } else {
                after_answer(move || list_ref.scroll_to_offset(px(0.), false));
            }
            previous.set(filters);
        } else if n > old {
            if following.get_untracked() && !reading.get_untracked() {
                after_answer(move || log.show_newest());
            } else {
                more.set(true);
            }
        }
    });
    let rows = list(
        move || log.rows.with(|rows| rows.len()),
        move |at| {
            let row = computed(move || log.row(at.index()));
            let identity = computed(move || page.description.with(|d| row.get()?.key(d)));
            let address = computed(move || match row.get() {
                Some(Row::Entry(i)) => Some(i),
                _ => None,
            });
            dynamic(move || {
                identity.get()?;
                row.get_untracked().map(|item| log.render(item, address))
            })
        },
    )
    .test_id("rp-activity-list")
    .flex_1()
    .min_w(px(0.))
    .min_h(px(0.))
    .element_ref(&list_ref)
    .on_layout(move |b: &Bounds<Points>| log.height.set(b.size.height.0))
    .estimated_item_size(px(43.))
    .key_at(move |i| {
        page.description
            .with(|d| log.rows.with(|items| items.get(i)?.key(d)))
    })
    .on_viewable_items_change(move |event: &ViewableItems| {
        let end = newest
            .get_untracked()
            .is_some_and(|i| event.indices().contains(&i))
            || event
                .indices()
                .contains(&log.rows.with_untracked(|v| v.len().saturating_sub(1)));
        following.set(end);
        if end {
            more.set(false)
        }
    });
    let rows = if let Some((i, offset)) = previous_position {
        after_answer(move || {
            list_ref.scroll_to_index(i as u32, Percentage(0.), px(-offset.0), false)
        });
        rows.initial_scroll_index(i)
    } else if let Some(i) = index.or(visit) {
        rows.initial_scroll_index(i)
    } else if missing {
        rows
    } else {
        match newest.get_untracked() {
            Some(i) if i + 2 < log.rows.with_untracked(|v| v.len()) => {
                after_answer(move || log.show_newest());
                rows.initial_scroll_index(i.saturating_sub(2))
            }
            _ => rows.initial_scroll_at_end(),
        }
    };
    let tall = signal(true);
    let controls = element_ref();
    let inside = signal(false);
    controls.on_focus_in(move || inside.set(true));
    controls.on_focus_out(move || inside.set(false));
    let choice = signal((nav::arrival().2 == Some(nav::Focus::from("find"))).then_some(true));
    let expanded = computed(move || choice.get().unwrap_or_else(|| inside.get() || tall.get()));
    let tools = filters::bar(log, choice, expanded);
    view()
        .test_id("rp-log")
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .on_layout(move |b: &Bounds<Points>| tall.set(b.size.height.0 >= 300.))
        .child(
            scroll()
                .test_id("rp-log-tools")
                .max_h(relative(0.48))
                .min_w(px(0.))
                .child(
                    view()
                        .min_w(px(0.))
                        .mx(px(12.))
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.))
                        .items_center()
                        .child(super::back_button().mx(px(0.)))
                        .child(
                            view()
                                .role(AccessibilityRole::Header)
                                .focusable(true)
                                .element_ref(&heading)
                                .focus(factory_ui_common::controls::focus_ring)
                                .test_id("rp-activity-heading")
                                .label("Activity")
                                .child(inspector::label("Activity")),
                        )
                        .child(when(
                            move || missing,
                            || inspector::body("This entry is no longer available."),
                        ))
                        .child(filters::summary(log, choice, expanded))
                        .child(when(
                            move || more.get(),
                            move || {
                                inspector::link("Show new activity", move || {
                                    log.show_newest();
                                    heading.focus();
                                    more.set(false);
                                    following.set(true);
                                })
                                .test_id("rp-show-new")
                            },
                        )),
                )
                .child(view().element_ref(&controls).min_w(px(0.)).child(tools)),
        )
        .child(rows)
}
