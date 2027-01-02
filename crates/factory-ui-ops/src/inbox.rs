//! Inbox view inside the primary window (`⌘I`, sidebar, and menu bar entryway)
//! matching `08 Inbox.png`.
//!
//! Displays every blocking agent request (permissions, questions, review gates,
//! and exhausted loops) in an oldest-first master-detail layout with keyboard
//! shortcuts, inline command editing, Always Allow rule previews, and answered
//! history.

use factory_config::{
    AlwaysAllowScope, AnsweredInboxItem, AttentionRequest, AttentionRequestBody,
    AttentionRequestKind, InboxFilter, LoopExhaustedDetail, PermissionDetail, QuestionDetail,
    ReviewDetail,
};
use factory_module_api::settings::Notice;
use factory_types::AgentProviderId;
use factory_ui_common::controls::{
    button, detail_tab_with_ref, detail_tabs, focus_ring, input, segment,
};
use nsh_core::{
    element::{IntoProp, KeyOptions, after_answer, on_key_with},
    keymap::When,
    prelude::*,
};

use factory_store as store;
use factory_ui_kit::{icons, long_text::TextInRow, palette, sidebar};

/// Right-hand toolbar controls rendered in the main window header while viewing Inbox.
pub fn inbox_header_controls() -> impl IntoElement {
    nsh_base::toolbar_group()
        .accessibility_label("Inbox")
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(inbox_filter_segmented_control())
        .child(pause_all_work_button())
}

/// Primary-window Inbox view: oldest-first master-detail split plus shortcut footer bar.
pub fn inbox_view() -> impl IntoElement {
    inbox(None)
}

/// Mounted directly until the new run page replaces the original layout.
pub fn inbox_with_reviews() -> impl IntoElement {
    store::review::watch_inbox_answers();
    inbox(Some(review_link))
}

type ReviewLink = fn(store::review::Target) -> AnyElement;

fn inbox(link: Option<ReviewLink>) -> impl IntoElement {
    bind_inbox_shortcuts();

    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(palette::canvas_bg())
        .text_color(palette::text_primary())
        .child(when(
            || store::work_pause_message().is_some(),
            || {
                text(|| store::work_pause_message().unwrap_or_default())
                    .test_id("work-pause-message")
                    .text_color(palette::pill_warning_text())
                    .bg(palette::pill_warning_bg())
                    .px(px(16.0))
                    .py(px(8.0))
            },
        ))
        .child(factory_ui_common::split::with_list(
            "Inbox list width",
            inbox_master_list(),
            inbox_detail_pane(link),
            326.0,
            226.0,
            370.0,
        ))
        .child(inbox_shortcut_footer())
}

fn bind_inbox_shortcuts() {
    let auto = KeyOptions {
        when: When::Auto,
        ..KeyOptions::default()
    };
    let always = KeyOptions {
        when: When::Always,
        ..KeyOptions::default()
    };
    let not_editing = KeyOptions {
        when: When::NotEditing,
        ..KeyOptions::default()
    };

    on_key_with("up", auto, |_| store::inbox_select_relative(-1));
    on_key_with("down", auto, |_| store::inbox_select_relative(1));
    on_key_with("mod+enter", always, |_| store::inbox_primary_answer());
    on_key_with("alt+mod+enter", always, |_| store::inbox_allow_for_run());
    on_key_with("mod+backspace", auto, |_| {
        store::inbox_secondary_deny_shortcut()
    });
    on_key_with("e", not_editing, |_| store::toggle_inbox_editing_command());
    on_key_with("o", not_editing, |_| store::inbox_open_selected_run());
}

// --- Toolbar Controls -------------------------------------------------------------------

fn inbox_filter_segmented_control() -> impl IntoElement {
    let mut track = nsh_base::toggle_group()
        .flex_row()
        .items_center()
        .h(px(30.0))
        .p(px(2.5))
        .rounded(px(8.0))
        .bg(palette::segmented_track_bg())
        .gap(px(2.0));

    for filter in InboxFilter::ALL {
        track = track.child(inbox_filter_segment(*filter));
    }

    track
}

fn inbox_filter_segment(filter: InboxFilter) -> impl IntoElement {
    let is_active = move || store::inbox_filter() == filter;
    let test_id = match filter {
        InboxFilter::All => "inbox-filter-all",
        InboxFilter::Permissions => "inbox-filter-permissions",
        InboxFilter::Questions => "inbox-filter-questions",
        InboxFilter::Reviews => "inbox-filter-reviews",
        InboxFilter::Setup => "inbox-filter-setup",
    };

    segment(
        move || match filter {
            InboxFilter::All => format!("All {}", store::pending_inbox_count()),
            other => other.label().to_owned(),
        },
        is_active,
    )
    .test_id(test_id)
    .accessibility_label(filter.label())
    .on_change(move |_: &bool| store::set_inbox_filter(filter))
}

fn pause_all_work_button() -> impl IntoElement {
    button()
        .test_id("inbox-pause-all")
        .accessibility_label(|| Some(SharedString::from(store::work_pause_label())))
        .disabled(|| store::work_pause_label() == "Pausing…")
        .on_press(store::toggle_pause_all_work)
        .h(px(30.0))
        .px(px(12.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || {
            if store::inbox_state().all_agents_paused {
                palette::pill_warning_border()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if store::inbox_state().all_agents_paused {
                palette::pill_warning_bg()
            } else {
                palette::control_bg()
            }
        })
        .flex_row()
        .items_center()
        .gap(px(6.5))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .child(dynamic(|| {
            if store::inbox_state().all_agents_paused {
                icons::play_filled(palette::pill_warning_text()).into_element()
            } else {
                icons::pause(palette::text_primary()).into_element()
            }
        }))
        .child(
            text(|| store::work_pause_label().to_owned())
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if store::inbox_state().all_agents_paused {
                        palette::pill_warning_text()
                    } else {
                        palette::text_primary()
                    }
                }),
        )
}

// --- Left Master List -------------------------------------------------------------------

fn inbox_master_list() -> impl IntoElement {
    let inbox = computed(store::inbox_state);
    let filter = computed(store::inbox_filter);
    let selected = computed(store::inbox_selected_id);
    let pending = computed(move || {
        inbox.with(|state| {
            state
                .pending_oldest_first(filter.get())
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let answered = computed(move || inbox.with(|state| state.answered_today.clone()));

    // Keep the list and each tab mounted across selection, draft and
    // status changes. Only the content of a changed request is redrawn.
    let list = element_ref();
    let toggle = element_ref();
    let list_focused = signal(false);
    let toggle_focused = signal(false);
    list.on_focus_in(move || list_focused.set(true));
    list.on_focus_out(move || list_focused.set(false));
    toggle.on_focus_in(move || toggle_focused.set(true));
    toggle.on_focus_out(move || toggle_focused.set(false));
    let rows_focused = computed(move || list_focused.get() && !toggle_focused.get());
    effect(move || {
        if selected.get().is_none() && rows_focused.get_untracked() {
            after_answer(move || toggle.focus());
        }
    });

    let requests = detail_tabs("Inbox requests")
        .p(px(10.0))
        .element_ref(&list)
        .gap(px(6.0))
        .child(
            text("Blocking a run · oldest first")
                .role(AccessibilityRole::Header)
                .px(px(6.0))
                .pt(px(2.0))
                .pb(px(4.0))
                .text_size(sidebar::label(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_muted()),
        )
        .child(when(
            move || pending.with(Vec::is_empty),
            move || {
                dynamic(move || {
                    inbox.with(|state| {
                        empty_requests(state.pending_count() == 0, state.active_agents_count == 0)
                    })
                })
            },
        ))
        .child(each(
            pending,
            |req| req.id.clone(),
            move |req, _| pending_tab(req, selected, rows_focused),
        ))
        .child(when(
            move || !answered.with(Vec::is_empty),
            move || answered_section(answered, selected, rows_focused, toggle),
        ));
    view()
        .test_id("inbox-list")
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .bg(palette::sidebar_bg())
        .child(scroll().flex_1().min_h(px(0.0)).child(requests))
}

fn pending_tab(
    req: ReadSignal<AttentionRequest>,
    selected: Memo<Option<String>>,
    rows_focused: Memo<bool>,
) -> impl IntoElement {
    let id = req.with(|r| r.id.clone());
    let current = computed(move || selected.with(|key| req.with(|r| key.as_ref() == Some(&r.id))));
    let label = move || req.with(|r| format!("Select {}", r.inbox_title));
    request_tab(id.clone(), label, current, rows_focused)
        .test_id(&format!("inbox-row-{id}"))
        .accessibility_description(move || {
            req.with(|r| {
                Some(SharedString::from(format!(
                    "{}, {}, {}{}",
                    r.breadcrumb(),
                    r.inbox_subtitle,
                    r.compact_age(),
                    r.deadline_badge
                        .as_ref()
                        .map(|s| format!(", {s}"))
                        .unwrap_or_default()
                )))
            })
        })
        .rounded(px(10.0))
        .child(dynamic(move || pending_list_row(&req.get(), current.get())))
}

fn answered_section(
    answered: Memo<Vec<AnsweredInboxItem>>,
    selected: Memo<Option<String>>,
    rows_focused: Memo<bool>,
    toggle: ElementRef,
) -> impl IntoElement {
    let expanded = computed(store::inbox_answered_expanded);
    let count = computed(move || answered.with(Vec::len));
    let trigger = nsh_base::accordion_trigger()
        .element_ref(&toggle)
        .test_id("inbox-answered-toggle")
        .focus_visible(focus_ring)
        .accessibility_label(move || {
            Some(SharedString::from(format!(
                "Answered today, {}",
                count.get()
            )))
        })
        .px(px(6.0))
        .py(sidebar::row_padding(5.0))
        .rounded(px(6.0))
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .child(dynamic(move || sidebar::disclosure(expanded.get())))
        .child(
            text(move || format!("Answered today · {}", count.get()))
                .text_size(sidebar::label(12.0))
                .font_weight(FontWeight::MEDIUM)
                .tabular_nums()
                .text_color(palette::text_muted()),
        );
    let panel = nsh_base::accordion_panel()
        .accessibility_label("Answered today")
        .gap(px(6.0))
        .child(each(
            // The panel retains its contents when closed. Unregister
            // the hidden tabs so navigation stops at the last visible row.
            move || {
                if expanded.get() {
                    answered.get()
                } else {
                    Vec::new()
                }
            },
            |item| item.id.clone(),
            move |item, _| answered_tab(item, selected, rows_focused),
        ));
    nsh_base::accordion()
        .value(move || {
            if expanded.get() {
                vec![SharedString::from("answered")]
            } else {
                Vec::new()
            }
        })
        .on_change(|_: &Vec<SharedString>| store::toggle_inbox_answered_expanded())
        .pt(px(8.0))
        .child(
            nsh_base::accordion_item()
                .value("answered")
                .gap(px(4.0))
                .child(nsh_base::accordion_header().child(trigger))
                .child(panel),
        )
}

fn answered_tab(
    item: ReadSignal<AnsweredInboxItem>,
    selected: Memo<Option<String>>,
    rows_focused: Memo<bool>,
) -> impl IntoElement {
    let id = item.with(|r| r.id.clone());
    let current = computed(move || selected.with(|key| item.with(|r| key.as_ref() == Some(&r.id))));
    let label = move || item.with(|r| format!("View answered request {}", r.title));
    request_tab(id.clone(), label, current, rows_focused)
        .test_id(&format!("inbox-answered-row-{id}"))
        .accessibility_description(move || {
            item.with(|r| {
                Some(SharedString::from(format!(
                    "{}, {}, {}, {}",
                    r.breadcrumb(),
                    r.subtitle,
                    r.outcome,
                    r.answered_ago
                )))
            })
        })
        .rounded(px(9.0))
        .child(dynamic(move || {
            answered_list_row(&item.get(), current.get())
        }))
}

fn request_tab(
    id: String,
    label: impl Fn() -> String + 'static,
    current: Memo<bool>,
    rows_focused: Memo<bool>,
) -> nsh_base::TabElement {
    let row = element_ref();
    // An answer shortcut can remove the row with focus. Follow its visible
    // successor, while a filter change outside the list keeps its own focus.
    effect(move || {
        if current.get() {
            // Answering can mount a new history tab with the same ID. Capture
            // focus before the old tab leaves and wait for the new ref to bind.
            let restore = rows_focused.get_untracked();
            after_answer(move || {
                row.reveal(
                    nsh_core::RevealOptions::default()
                        .vertical(nsh_core::ScrollAlignment::Nearest)
                        .animated(false),
                );
                if restore {
                    row.focus();
                }
            });
        }
    });
    detail_tab_with_ref(move || Some(SharedString::from(label())), &row)
        .selected(current)
        .on_press(move || {
            if !current.get_untracked() {
                store::inbox_select_request(&id);
            }
        })
}

fn empty_requests(none: bool, idle: bool) -> impl IntoElement {
    let (title, description) = if none {
        let message = if idle {
            "Permissions, questions, and review gates will appear here when workflows need your input."
        } else {
            "Agents are running autonomously."
        };
        ("No waiting requests", message)
    } else {
        (
            "No matching requests",
            "Switch to All to see other waiting agents.",
        )
    };
    view()
        .mx(px(4.0))
        .p(px(14.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .gap(px(3.0))
        .child(
            text(title)
                .text_size(sidebar::label(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text(description)
                .text_size(sidebar::label(11.5))
                .text_color(palette::text_muted()),
        )
}

fn kind_icon(kind: AttentionRequestKind, selected: bool) -> icons::Icon {
    let color = if selected {
        palette::nav_active_fg()
    } else {
        match kind {
            AttentionRequestKind::LoopExhausted => palette::workflow_now_amber(),
            AttentionRequestKind::Review => palette::review_amber(),
            AttentionRequestKind::Question => palette::link_blue(),
            AttentionRequestKind::Permission => palette::text_secondary(),
            AttentionRequestKind::Setup => palette::warning_icon(),
        }
    };
    match kind {
        AttentionRequestKind::LoopExhausted => icons::loop_arrows(color),
        AttentionRequestKind::Review => icons::shield_approval(color),
        AttentionRequestKind::Question => icons::question_bubble(color),
        AttentionRequestKind::Permission => icons::lock_permission(color),
        AttentionRequestKind::Setup => icons::alert_circle(color),
    }
}

fn pending_list_row(req: &AttentionRequest, selected: bool) -> impl IntoElement + use<> {
    let title_color = if selected {
        palette::nav_active_fg()
    } else {
        palette::text_primary()
    };
    let meta_color = if selected {
        palette::nav_active_muted_fg()
    } else {
        palette::text_muted()
    };
    let subtitle_color = if selected {
        palette::nav_active_fg()
    } else {
        palette::text_secondary()
    };

    let mut content = view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(2.5))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(req.inbox_title.clone())
                        .flex_1()
                        .text_size(sidebar::label(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(title_color)
                        .truncate(),
                )
                .child(
                    text(req.compact_age())
                        .text_size(sidebar::label(11.5))
                        .tabular_nums()
                        .text_color(meta_color),
                ),
        )
        .child(
            text(req.breadcrumb())
                .text_size(sidebar::label(11.5))
                .text_color(meta_color)
                .truncate(),
        )
        .child(
            text(req.inbox_subtitle.clone())
                .text_size(sidebar::label(12.0))
                .text_color(subtitle_color)
                .truncate(),
        );

    if let Some(deadline) = &req.deadline_badge {
        content = content.child(
            view().pt(px(3.0)).flex_row().child(
                view()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded_full()
                    .border_1()
                    .border_color(if selected {
                        palette::inbox_selected_pill_border()
                    } else {
                        palette::divider_color()
                    })
                    .bg(if selected {
                        palette::nav_active_badge_bg()
                    } else {
                        palette::subtle_surface_bg()
                    })
                    .child(
                        text(deadline.clone())
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .tabular_nums()
                            .text_color(if selected {
                                palette::nav_active_fg()
                            } else {
                                palette::text_muted()
                            }),
                    ),
            ),
        );
    }

    view()
        .w_full()
        .px(px(10.0))
        .py(sidebar::row_padding(10.0))
        .rounded(px(10.0))
        .bg(if selected {
            palette::nav_active_bg()
        } else {
            palette::transparent()
        })
        .hover(move |s| {
            if selected {
                s
            } else {
                s.bg(palette::sidebar_hover_bg())
            }
        })
        .active(|s| s.opacity(0.9))
        .flex_row()
        .items_start()
        .gap(px(9.0))
        .child(
            view()
                .pt(px(2.0))
                .child(kind_icon(req.kind, selected).in_sidebar()),
        )
        .child(content)
}

fn answered_list_row(item: &AnsweredInboxItem, selected: bool) -> impl IntoElement + use<> {
    let title_color = if selected {
        palette::nav_active_fg()
    } else {
        palette::text_secondary()
    };
    let meta_color = if selected {
        palette::nav_active_muted_fg()
    } else {
        palette::text_muted()
    };

    view()
        .w_full()
        .px(px(10.0))
        .py(sidebar::row_padding(8.0))
        .rounded(px(9.0))
        .bg(if selected {
            palette::nav_active_bg()
        } else {
            palette::transparent()
        })
        .hover(move |s| {
            if selected {
                s
            } else {
                s.bg(palette::sidebar_hover_bg())
            }
        })
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .child(
            view().pt(px(2.0)).child(
                icons::check(if selected {
                    palette::nav_active_fg()
                } else {
                    palette::success_text()
                })
                .in_sidebar(),
            ),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            text(item.subtitle.clone())
                                .flex_1()
                                .text_size(sidebar::label(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(title_color)
                                .truncate(),
                        )
                        .child(
                            text(item.answered_ago.clone())
                                .text_size(px(10.5))
                                .text_color(meta_color),
                        ),
                )
                .child(
                    text(item.outcome.clone())
                        .text_size(sidebar::label(11.0))
                        .text_color(meta_color)
                        .truncate(),
                ),
        )
}

// --- Right Detail Pane ------------------------------------------------------------------

fn inbox_detail_pane(link: Option<ReviewLink>) -> impl IntoElement {
    // Draft changes share the Inbox signal. Keep the question's radio group
    // mounted while its selection changes so the next arrow stays in it.
    let pending = computed(store::inbox_selected_pending);
    let feedback = computed(store::inbox_feedback);
    view()
        .test_id("inbox-detail-pane")
        .role(AccessibilityRole::TabPanel)
        .label("Request details")
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .bg(palette::card_bg())
        .child(dynamic(move || {
            if let Some(req) = pending.get() {
                pending_detail_surface(&req, feedback.get(), link).into_element()
            } else if let Some(ans) = store::inbox_selected_answered() {
                answered_detail_surface(&ans).into_element()
            } else {
                empty_detail_surface().into_element()
            }
        }))
}

fn empty_detail_surface() -> impl IntoElement {
    let active_agents = store::inbox_state().active_agents_count;
    let subtitle = if active_agents == 0 {
        "No agents are waiting for your input right now. Blocking permission requests, questions, and review gates will appear here when workflows run."
    } else {
        "No agents are waiting for your input right now. Other runs keep going in the background."
    };

    view()
        .test_id("inbox-empty-state")
        .flex_1()
        .items_center()
        .justify_center()
        .p(px(32.0))
        .gap(px(8.0))
        .child(
            view()
                .w(px(40.0))
                .h(px(40.0))
                .rounded_full()
                .bg(palette::status_success_bg())
                .items_center()
                .justify_center()
                .child(icons::check(palette::success_text())),
        )
        .child(
            text("All caught up")
                .text_size(px(18.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text(subtitle)
                .text_center()
                .text_size(px(13.0))
                .text_color(palette::text_muted()),
        )
}

fn answered_detail_surface(item: &AnsweredInboxItem) -> impl IntoElement {
    let deleted = store::run_deleted(&item.project_name, item.run_number);
    let mut card = view()
        .p(px(16.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .gap(px(8.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                // A long outcome is cut with an ellipsis beside the time, which stays whole.
                .child(
                    view()
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .px(px(9.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(palette::status_success_bg())
                        .child(
                            text(item.outcome.clone())
                                .shrink_and_truncate()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::success_text()),
                        ),
                )
                .child(
                    text(item.answered_ago.clone())
                        .flex_shrink_0()
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(
            text(item.subtitle.clone())
                .app_class("font-mono")
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        );

    if let Some(note) = &item.note {
        card = card.child(
            text(format!("Note sent: {note}"))
                .text_size(px(12.5))
                .text_color(palette::text_secondary()),
        );
    }

    scroll().flex_1().min_h(px(0.0)).child(
        view()
            .p(px(26.0))
            .gap(px(14.0))
            .child(
                text(item.breadcrumb())
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
            )
            .child(
                text(item.title.clone())
                    .text_size(px(21.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
            )
            .child(
                view().flex_row().items_center().gap(px(10.0)).child(
                    button()
                        .test_id("inbox-open-run")
                        .disabled(deleted)
                        .on_press(store::inbox_open_selected_run)
                        .child(
                            text(if deleted { "Run deleted" } else { "Open run" })
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::link_blue()),
                        ),
                ),
            )
            .child(card),
    )
}

fn pending_detail_surface(
    req: &AttentionRequest,
    feedback: Option<String>,
    link: Option<ReviewLink>,
) -> impl IntoElement {
    let mut body = view().p(px(26.0)).gap(px(16.0)).child(detail_header(req));

    if let Some(msg) = feedback {
        // A long message wraps beside its icon, which stays level with its first line.
        body = body.child(
            view()
                .test_id("inbox-feedback")
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::intake_banner_border())
                .bg(palette::intake_banner_bg())
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .child(icons::info_circle(palette::link_blue()))
                .child(
                    text(msg)
                        .test_id("inbox-feedback-text")
                        .shrink_and_wrap()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        );
    }

    body = body.child(agent_why_callout(
        req.badge_agent(),
        req.badge_module(),
        &req.why_text,
    ));

    match &req.body {
        AttentionRequestBody::Permission(detail) => {
            body = body.child(permission_detail_section(req, detail));
        }
        AttentionRequestBody::Conversation {
            run_id, questions, ..
        } => {
            body = body.child(conversation_section(req, run_id, questions));
        }
        AttentionRequestBody::Question(detail) => {
            body = body.child(question_detail_section(req, detail));
        }
        AttentionRequestBody::Review(detail) => {
            body = body.child(review_detail_section(req, detail, link));
        }
        AttentionRequestBody::LoopExhausted(detail) => {
            body = body.child(loop_exhausted_detail_section(req, detail));
        }
        AttentionRequestBody::McpProblem(detail) => {
            body = body.child(mcp_problem_detail_section(req, detail));
        }
        AttentionRequestBody::SecretProblem(detail) => {
            body = body.child(secret_problem_detail_section(req, detail));
        }
        AttentionRequestBody::AgentsMoved(detail) => {
            body = body.child(agents_moved_detail_section(detail));
        }
        AttentionRequestBody::RunHeld(detail) => {
            body = body.child(run_held_detail_section(detail));
        }
        AttentionRequestBody::ModuleNotice(detail) => {
            body = body.child(module_notice_detail_section(detail));
        }
        AttentionRequestBody::ModuleStopped { .. } => {
            body = body.child(stopped_module_section(req));
        }
    }

    let trigger = element_ref();
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(scroll().flex_1().min_h(px(0.0)).child(body))
        .child(
            nsh_base::collapsible()
                .open(store::inbox_waiting_rules_open)
                .flex_shrink_0()
                .child(detail_timeout_bar(&req.timeout_footer, trigger))
                .content(dynamic(move || waiting_rules_panel(trigger))),
        )
}

fn detail_header(req: &AttentionRequest) -> impl IntoElement {
    view()
        .gap(px(8.0))
        .child(
            text(req.breadcrumb())
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
        .child(
            text(req.inbox_title.clone())
                .text_size(px(22.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        // The pills and Open run go on to the next line when they don't fit, and a status too
        // long for the pane, such as a step's long title, is cut with an ellipsis.
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    view()
                        .test_id("inbox-status-pill")
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .px(px(9.0))
                        .py(px(3.5))
                        .rounded_full()
                        .bg(palette::status_warning_bg())
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(icons::pause(palette::attempt_banner_text()))
                        .child(
                            text(req.status_pill.clone())
                                .test_id("inbox-status-pill-text")
                                .shrink_and_truncate()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::attempt_banner_text()),
                        ),
                )
                .child(
                    view()
                        .px(px(9.5))
                        .py(px(3.5))
                        .rounded_full()
                        .bg(palette::subtle_surface_bg())
                        .child(
                            text("Other runs keep going")
                                .text_size(px(11.5))
                                .text_color(palette::text_muted()),
                        ),
                )
                .child(
                    button()
                        .test_id("inbox-open-run")
                        .accessibility_label("Open run")
                        .on_press(store::inbox_open_selected_run)
                        .px(px(4.0))
                        .py(px(2.0))
                        .active(|s| s.opacity(0.75))
                        .child(
                            text("Open run")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::link_blue()),
                        ),
                ),
        )
}

/// Why the item waits, beside the badge of the agent it came from, or of the module that posted
/// it.
fn agent_why_callout(
    agent: Option<&AgentProviderId>,
    module: Option<&str>,
    why_text: &str,
) -> impl IntoElement {
    let mut callout = view()
        .test_id("inbox-why-callout")
        .px(px(14.0))
        .py(px(11.0))
        .rounded(px(9.0))
        .bg(palette::subtle_surface_bg())
        .flex_row()
        .items_center()
        .gap(px(10.0));
    if let Some(agent) = agent {
        callout = callout.child(
            view()
                .test_id("inbox-why-agent-badge")
                .w(px(22.0))
                .h(px(22.0))
                .flex_shrink_0()
                .rounded(px(5.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_bg())
                .items_center()
                .justify_center()
                .child(
                    text({
                        let agent = agent.clone();
                        move || store::agent_badge(&agent)
                    })
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_secondary()),
                ),
        );
    }
    if let Some(module) = module {
        callout = callout.child(factory_ui_common::module_view::module_badge(
            module,
            "inbox-why-module-badge",
        ));
    }
    // A long reason wraps beside "Why:", which stays on one line.
    callout.child(
        view()
            .flex_1()
            .min_w(px(0.0))
            .flex_row()
            .gap(px(4.0))
            .child(
                text("Why:")
                    .flex_shrink_0()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
            )
            .child(
                text(why_text.to_owned())
                    .test_id("inbox-why-text")
                    .shrink_and_wrap()
                    .text_size(px(12.5))
                    .text_color(palette::text_secondary()),
            ),
    )
}

// --- Permission Detail ------------------------------------------------------------------

fn permission_detail_section(req: &AttentionRequest, detail: &PermissionDetail) -> AnyElement {
    let editing = store::inbox_editing_command();
    let edited_command = store::inbox_edited_command();
    let always_allow_open = store::inbox_always_allow_open();
    let always_allow_pattern = store::inbox_always_allow_pattern();

    let mut risk_row = view().flex_row().flex_wrap().items_center().gap(px(7.0));
    for tag in &detail.risk_tags {
        let mut pill = view()
            .px(px(9.0))
            .py(px(3.5))
            .rounded_full()
            .border_1()
            .flex_row()
            .items_center()
            .gap(px(5.0));

        if tag.is_warning {
            pill = pill
                .border_color(palette::pill_warning_border())
                .bg(palette::pill_warning_bg());
        } else {
            pill = pill
                .border_color(palette::border_color())
                .bg(palette::card_bg());
        }

        if tag.has_globe {
            pill = pill.child(icons::globe(if tag.is_warning {
                palette::pill_warning_text()
            } else {
                palette::text_muted()
            }));
        }

        pill = pill.child(
            text(tag.label.clone())
                .text_size(px(11.5))
                .font_weight(if tag.is_warning {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if tag.is_warning {
                    palette::pill_warning_text()
                } else {
                    palette::text_secondary()
                }),
        );
        risk_row = risk_row.child(pill);
    }

    if detail.once_only {
        return once_only_permission_section(detail, risk_row).into_element();
    }

    let command_card = view()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(
            view()
                .px(px(14.0))
                .py(px(9.0))
                .bg(palette::subtle_surface_bg())
                .border_b_1()
                .border_color(palette::border_color())
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            text("Run command")
                                .flex_shrink_0()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(permission_location(detail)),
                )
                .child(
                    button()
                        .test_id("inbox-edit-command-btn")
                        .accessibility_label("Edit Before Allowing")
                        .on_press(store::toggle_inbox_editing_command)
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(6.5))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::sidebar_hover_bg()))
                        .active(|s| s.opacity(0.8))
                        .child(
                            text(if editing {
                                "Done Editing"
                            } else {
                                "Edit Before Allowing"
                            })
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_primary()),
                        ),
                ),
        )
        .child(
            view()
                .p(px(14.0))
                .gap(px(12.0))
                .child(if editing {
                    input("Command to run")
                        .test_id("inbox-command-input")
                        .value(edited_command)
                        .on_change(|value: &str| store::set_inbox_edited_command(value.to_owned()))
                        .h(px(34.0))
                        .px(px(10.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::nav_active_bg())
                        .bg(palette::control_bg())
                        .app_class("font-mono")
                        .text_size(px(13.0))
                        .text_color(palette::text_primary())
                        .into_element()
                } else {
                    text(if edited_command.trim().is_empty() {
                        detail.command.clone()
                    } else {
                        edited_command
                    })
                    .app_class("font-mono")
                    .text_size(px(13.0))
                    .text_color(palette::text_primary())
                    .into_element()
                })
                .child(risk_row),
        );

    let actions_row = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .max_w(relative(1.0))
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    button()
                        .test_id("inbox-allow-once")
                        .accessibility_label("Allow Once")
                        .on_press(store::inbox_allow_once)
                        .h(px(34.0))
                        .px(px(16.0))
                        .rounded(px(8.0))
                        .bg(palette::nav_active_bg())
                        .items_center()
                        .justify_center()
                        .active(|s| s.opacity(0.85))
                        .child(
                            text("Allow Once")
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                )
                .child(
                    button()
                        .test_id("inbox-allow-run")
                        .accessibility_label("Allow for This Run")
                        .on_press(store::inbox_allow_for_run)
                        .h(px(34.0))
                        .px(px(14.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .active(|s| s.opacity(0.82))
                        .child(
                            text("Allow for This Run")
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    button()
                        .test_id("inbox-always-allow-btn")
                        .accessibility_label("Always Allow...")
                        .on_press(store::toggle_inbox_always_allow_open)
                        .h(px(34.0))
                        .px(px(14.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(if always_allow_open {
                            palette::nav_active_bg()
                        } else {
                            palette::border_color()
                        })
                        .bg(palette::control_bg())
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .active(|s| s.opacity(0.82))
                        .child(
                            text("Always Allow...")
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        )
                        .child(icons::chevron_down(palette::text_muted())),
                ),
        )
        .child(
            button()
                .test_id("inbox-deny-btn")
                .accessibility_label("Deny")
                .on_press(store::inbox_deny_selected)
                .h(px(34.0))
                .px(px(16.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::pill_error_bg()))
                .active(|s| s.opacity(0.82))
                .child(
                    text("Deny")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::destructive_text()),
                ),
        );

    let mut rule_box = view()
        .p(px(14.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::inbox_rule_box_border())
        .bg(palette::inbox_rule_box_bg())
        .gap(px(6.0))
        .child(
            text(format!(
                "Always Allow adds this rule to the {} workflow",
                req.workflow_name
            ))
            .text_size(px(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_primary()),
        );

    if always_allow_open {
        rule_box = rule_box
            .child(
                input("Rule pattern")
                    .test_id("inbox-rule-pattern-input")
                    .value(always_allow_pattern)
                    .on_change(|v: &str| store::set_inbox_always_allow_pattern(v.to_owned()))
                    .h(px(32.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(palette::field_border())
                    .bg(palette::control_bg())
                    .app_class("font-mono")
                    .text_size(px(12.5))
                    .text_color(palette::text_primary()),
            )
            .child(
                view()
                    .pt(px(2.0))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(always_allow_scope_button(AlwaysAllowScope::Workflow))
                    .child(always_allow_scope_button(AlwaysAllowScope::Project))
                    .child(always_allow_scope_button(AlwaysAllowScope::Global)),
            );
    } else {
        rule_box = rule_box.child(
            text(detail.always_allow_pattern.clone())
                .app_class("font-mono")
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        );
    }

    rule_box = rule_box.child(
        text(detail.always_allow_note.clone())
            .text_size(px(11.5))
            .text_color(palette::text_muted()),
    );

    view()
        .gap(px(16.0))
        .child(command_card)
        .child(actions_row)
        .child(rule_box)
        .child(note_to_agent_section(
            "(sent with Deny, optional)",
            &req.note_placeholder,
        ))
        .into_element()
}

/// Where a permission question's command runs, beside its card's heading: "on <machine> in <dir>".
/// A working directory too long for the room left is cut in its middle, so the end of its path
/// still shows.
fn permission_location(detail: &PermissionDetail) -> Text {
    text(format!(
        "on {} in {}",
        detail.machine_name, detail.working_dir
    ))
    .test_id("inbox-permission-location")
    .shrink_and_truncate_middle()
    .text_size(px(12.0))
    .text_color(palette::text_muted())
}

/// An agent's live question about a network host or a sandbox escape: what it asks for in full,
/// a warning when allowing it drops the sandbox, and only Allow Once and Deny. Nothing here
/// allows it for longer, and the command can't be edited (the agent runs its own).
fn once_only_permission_section(detail: &PermissionDetail, risk_row: View) -> impl IntoElement {
    let (heading, value) = match (&detail.network_host, detail.warning.is_some()) {
        (Some(host), false) => ("Network access", host.clone()),
        _ => ("Run command outside the sandbox", detail.command.clone()),
    };
    let mut body = view()
        .p(px(14.0))
        .gap(px(12.0))
        .child(
            text(value)
                .selectable(true)
                .app_class("font-mono")
                .text_size(px(13.0))
                .text_color(palette::text_primary()),
        )
        .child(risk_row);
    if let Some(warning) = detail.warning.clone() {
        body = body.child(
            view()
                .test_id("inbox-permission-warning")
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .px(px(11.0))
                .py(px(9.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::pill_warning_border())
                .bg(palette::pill_warning_bg())
                .child(icons::alert_circle(palette::pill_warning_text()))
                .child(
                    text(warning)
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::pill_warning_text()),
                ),
        );
    }
    let card = view()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(
            view()
                .px(px(14.0))
                .py(px(9.0))
                .bg(palette::subtle_surface_bg())
                .border_b_1()
                .border_color(palette::border_color())
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(
                    text(heading)
                        .flex_shrink_0()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(permission_location(detail)),
        )
        .child(body);

    let actions = view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            button()
                .test_id("inbox-allow-once")
                .accessibility_label("Allow Once")
                .on_press(store::inbox_allow_once)
                .h(px(34.0))
                .px(px(16.0))
                .rounded(px(8.0))
                .bg(palette::nav_active_bg())
                .items_center()
                .justify_center()
                .active(|s| s.opacity(0.85))
                .child(
                    text("Allow Once")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        )
        .child(
            button()
                .test_id("inbox-deny-btn")
                .accessibility_label("Deny")
                .on_press(store::inbox_deny_selected)
                .h(px(34.0))
                .px(px(16.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::pill_error_bg()))
                .active(|s| s.opacity(0.82))
                .child(
                    text("Deny")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::destructive_text()),
                ),
        );

    view()
        .gap(px(16.0))
        .child(card)
        .child(actions)
        .child(
            text("Bruk only ever allows this once. To let a host through every time, trust it in Project Settings \u{203a} Agents & limits.")
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
}

fn always_allow_scope_button(scope: AlwaysAllowScope) -> impl IntoElement {
    let test_id = match scope {
        AlwaysAllowScope::Workflow => "inbox-save-rule-workflow",
        AlwaysAllowScope::Project => "inbox-save-rule-project",
        AlwaysAllowScope::Global => "inbox-save-rule-global",
    };
    let is_primary = scope == AlwaysAllowScope::Workflow;
    button()
        .test_id(test_id)
        .accessibility_label(format!("Save Always Allow rule for {}", scope.label()))
        .on_press(move || store::inbox_always_allow(scope))
        .h(px(28.0))
        .px(px(11.0))
        .rounded(px(6.5))
        .border_1()
        .border_color(if is_primary {
            palette::nav_active_bg()
        } else {
            palette::border_color()
        })
        .bg(if is_primary {
            palette::nav_active_bg()
        } else {
            palette::control_bg()
        })
        .items_center()
        .justify_center()
        .active(|s| s.opacity(0.82))
        .child(
            text(format!("Save · {}", scope.label()))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_primary {
                    palette::nav_active_fg()
                } else {
                    palette::text_primary()
                }),
        )
}

// --- Question Detail --------------------------------------------------------------------

fn conversation_section(
    req: &AttentionRequest,
    run_id: &str,
    questions: &[factory_types::AgentQuestion],
) -> impl IntoElement {
    let round = req.id.clone();
    let sending = computed(move || store::sending_answers(&round));
    let mut form = view().gap(px(14.0));
    for (index, item) in questions.iter().enumerate() {
        let mut card = view()
            .p(px(16.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_bg())
            .gap(px(10.0))
            .child(
                text(format!("{}. {}", index + 1, item.question))
                    .shrink_and_wrap()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
            );
        if !item.options.is_empty() {
            let mut choices = view().flex_row().flex_wrap().gap(px(8.0));
            for (option, label) in item.options.iter().enumerate() {
                let id = req.id.clone();
                let answer = label.clone();
                choices = choices.child(
                    button()
                        .test_id(&format!("inbox-suggestion-{index}-{option}"))
                        .disabled(sending)
                        .accessibility_label(label.clone())
                        .on_press(move || store::set_answer_draft(&id, index, answer.clone()))
                        .max_w(relative(1.0))
                        .px(px(12.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(
                            text(label.clone())
                                .shrink_and_wrap()
                                .text_size(px(13.0))
                                .text_color(palette::text_primary()),
                        ),
                );
            }
            card = card.child(choices);
        }
        let read = req.id.clone();
        let write = read.clone();
        form = form.child(
            card.child(
                input(format!("Answer to {}", item.question))
                    .test_id(&format!("inbox-answer-{index}"))
                    .readonly(sending)
                    .placeholder("Type your answer…")
                    .value(move || store::answer_draft(&read, index))
                    .on_change(move |value: &str| {
                        store::set_answer_draft(&write, index, value.into())
                    })
                    .h(px(36.0))
                    .px(px(12.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette::field_border())
                    .bg(palette::control_bg())
                    .text_size(px(13.0))
                    .text_color(palette::text_primary()),
            ),
        );
    }
    let id = req.id.clone();
    let run = run_id.to_owned();
    form.child(
        view()
            .flex_row()
            .flex_wrap()
            .gap(px(8.0))
            .child(review_answer_button(
                "inbox-send-answers",
                "Send Answers",
                true,
                sending,
                move || store::send_answers(&id),
            ))
            .child(review_answer_button(
                "inbox-stop-conversation",
                "Stop Run",
                false,
                false,
                move || {
                    store::stop_workflow_run_by_id(&run);
                },
            )),
    )
}

fn question_detail_section(req: &AttentionRequest, detail: &QuestionDetail) -> impl IntoElement {
    let chosen = computed(store::inbox_question_choice);

    let mut options_col = nsh_base::radio_group()
        .accessibility_label(detail.prompt.clone())
        .gap(px(8.0));
    for opt in &detail.options {
        let option = opt.label.clone();
        let is_selected = move || chosen.get().as_ref() == Some(&option);
        let label = opt.label.clone();
        let test_id = format!("inbox-question-opt-{}", opt.id);

        options_col = options_col.child(
            nsh_base::radio()
                .checked(is_selected)
                .focus_visible(factory_ui_common::controls::focus_ring)
                .test_id(&test_id)
                .accessibility_label(opt.label.clone())
                .on_change(move |_: &bool| store::set_inbox_question_choice(label.clone()))
                .w_full()
                .p(px(12.0))
                .rounded(px(9.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .checked_style(|s| {
                    s.border_color(palette::card_selected_border())
                        .bg(palette::card_selected_bg())
                })
                .items_start()
                .gap(px(3.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            text(opt.label.clone())
                                .shrink_and_wrap()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(when(opt.recommended, || {
                            view()
                                .flex_shrink_0()
                                .px(px(7.0))
                                .py(px(1.5))
                                .rounded_full()
                                .bg(palette::status_running_bg())
                                .child(
                                    text("Recommended")
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::link_blue()),
                                )
                        })),
                )
                .child(
                    text(opt.detail.clone())
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        );
    }

    let question_card = view()
        .p(px(16.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .gap(px(12.0))
        .child(
            text(detail.prompt.clone())
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(options_col);

    let actions = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .max_w(relative(1.0))
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    button()
                        .test_id("inbox-send-answer")
                        .accessibility_label("Send Answer")
                        .on_press(store::inbox_answer_question)
                        .h(px(34.0))
                        .px(px(16.0))
                        .rounded(px(8.0))
                        .bg(palette::nav_active_bg())
                        .items_center()
                        .justify_center()
                        .active(|s| s.opacity(0.85))
                        .child(
                            text("Send Answer")
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                )
                .child(
                    button()
                        .test_id("inbox-let-agent-decide")
                        .accessibility_label("Let Agent Decide")
                        .on_press(store::inbox_let_agent_decide)
                        .h(px(34.0))
                        .px(px(14.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(
                            text("Let Agent Decide")
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                ),
        )
        .child(
            text(format!("Default: {}", detail.default_if_unanswered))
                .shrink_and_wrap()
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );

    view()
        .gap(px(16.0))
        .child(question_card)
        .child(actions)
        .child(note_to_agent_section(
            "(custom answer, optional)",
            &req.note_placeholder,
        ))
}

// --- Review Gate Detail -----------------------------------------------------------------

fn review_detail_section(
    req: &AttentionRequest,
    detail: &ReviewDetail,
    link: Option<ReviewLink>,
) -> impl IntoElement {
    let mut files_list = view().gap(px(6.0));
    for file in &detail.files {
        files_list = files_list.child(review_file_row(
            &file.path,
            u64::from(file.additions),
            u64::from(file.deletions),
        ));
    }

    let summary_card = view()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(
            view()
                .px(px(14.0))
                .py(px(9.0))
                .bg(palette::subtle_surface_bg())
                .border_b_1()
                .border_color(palette::border_color())
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                // A long branch is cut in its middle, so the base it goes into still shows beside
                // the tests' summary, which stays whole.
                .child(
                    view()
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icons::git_branch(palette::text_secondary()))
                        .child(
                            text(format!("{} → {}", detail.branch, detail.base_branch))
                                .test_id("inbox-review-branch")
                                .shrink_and_truncate_middle()
                                .app_class("font-mono")
                                .text_size(px(12.0))
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    text(detail.tests_summary.clone())
                        .test_id("inbox-review-tests")
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::success_text()),
                ),
        )
        .child(
            view()
                .p(px(14.0))
                .gap(px(12.0))
                .child(
                    text(detail.summary.clone())
                        .text_size(px(13.0))
                        .text_color(palette::text_secondary()),
                )
                .child(files_list),
        );

    // A gate with choices of its own offers them in place of Approve and Request Changes
    // (BRUK-171), the first as the main one. They take the room Stop Run leaves them, and go on
    // to more lines when they don't fit there.
    let blocked = signal(false);
    let files = factory_ui_common::artifacts::panel(
        store::artifacts::Source::Gate(req.id.clone()),
        blocked,
    );
    let mut answers = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0));
    if detail.choices.is_empty() {
        let approve = req.id.clone();
        let revise = req.id.clone();
        answers = answers
            .child(review_answer_button(
                "inbox-approve-review",
                req.primary_action_label(),
                true,
                blocked,
                move || store::inbox_answer_review(&approve, store::ReviewAction::Approve),
            ))
            .child(review_answer_button(
                "inbox-request-changes",
                "Request Changes",
                false,
                false,
                move || store::inbox_answer_review(&revise, store::ReviewAction::RequestChanges),
            ));
    } else {
        for (index, choice) in detail.choices.iter().enumerate() {
            let id = choice.id.clone();
            let gate = req.id.clone();
            answers = answers.child(review_answer_button(
                &format!("inbox-gate-choice-{}", choice.id),
                &choice.label,
                index == 0,
                blocked,
                move || store::inbox_answer_review(&gate, store::ReviewAction::Choice(&id)),
            ));
        }
    }
    let note_label = if detail.choices.is_empty() {
        "(sent with Request Changes, optional)"
    } else {
        "(sent with your choice, optional)"
    };
    // A gate that offers a parallel block's lanes (BRUK-178) shows what each would keep.
    let lane_choices = detail
        .choices
        .iter()
        .any(|choice| !choice.files.is_empty())
        .then(|| {
            let mut lanes = view().gap(px(12.0));
            for choice in &detail.choices {
                let mut files = view()
                    .test_id(&format!("inbox-gate-choice-files-{}", choice.id))
                    .gap(px(6.0))
                    .child(
                        text(choice.label.clone())
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_primary()),
                    );
                if choice.files.is_empty() {
                    files = files.child(
                        text("No files changed")
                            .text_size(px(12.0))
                            .text_color(palette::text_muted()),
                    );
                }
                for file in &choice.files {
                    files = files.child(review_file_row(
                        &file.path,
                        file.additions as u64,
                        file.deletions as u64,
                    ));
                }
                lanes = lanes.child(files);
            }
            lanes
        });

    let is_demo = store::demo_mode() && link.is_none();
    let gate = req.id.clone();
    let current = computed(move || store::review::target(&gate));
    let controls = if is_demo {
        answers.into_element()
    } else {
        dynamic(move || {
            current.get().map(|t| {
                factory_ui_common::review::controls(
                    t,
                    blocked,
                    factory_ui_common::review::Surface::Inbox,
                )
            })
        })
        .into_element()
    };
    let actions = view()
        .gap(px(10.0))
        .flex_row()
        .items_start()
        .child(view().min_w(px(0.)).flex_1().child(controls))
        .child(
            button()
                .test_id("inbox-stop-review-run")
                .accessibility_label("Stop Run")
                .on_press(store::inbox_stop_exhausted_run)
                .flex_shrink_0()
                .h(px(34.0))
                .px(px(14.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::pill_error_bg()))
                .child(
                    text("Stop Run")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::destructive_text()),
                ),
        );

    view()
        .gap(px(16.0))
        .child(link.map(|show| dynamic(move || current.get().map(show))))
        .child(summary_card)
        .child(files)
        .child(lane_choices)
        .child(actions)
        .child(is_demo.then(|| note_to_agent_section(note_label, &req.note_placeholder)))
}

fn review_link(t: store::review::Target) -> AnyElement {
    use store::{review::Original, run_page as nav};
    let mut body = view().gap(px(6.)).min_w(px(0.));
    let info = match nsh_core::element::untracked(|| t.review_data()) {
        Original::Empty => return body.into_element(),
        Original::Available => None,
        Original::Missing => {
            Some("The original change wasn’t recorded. Start a new run for a fresh review.")
        }
        Original::Unreadable => Some(
            "The original change can’t be read in full. Restore the checkout and start a new run for a fresh review.",
        ),
        Original::OutsideGit => {
            Some("Git changes are unavailable. Check any required local files here.")
        }
    };
    if let Some(message) = info {
        body = body.child(
            text(message)
                .text_size(px(13.))
                .text_color(palette::text_secondary()),
        );
    }
    let anchor = element_ref();
    anchor.on_focus_in(move || anchor.reveal(RevealOptions::default().animated(false)));
    let key = nav::Focus::Named(format!("inbox-review-{}", t.gate));
    if nav::arrival().2.as_ref() == Some(&key) {
        after_answer(move || {
            if anchor.node().is_some() && nav::arrival().2.as_ref() == Some(&key) {
                anchor.focus();
                anchor.set_accessibility_focus();
                nav::arrived(&key);
            }
        });
    }
    body.child(
        button()
            .test_id("inbox-look-at-change")
            .element_ref(&anchor)
            .accessibility_label("Look at the change")
            .accessibility_description(format!(
                "Original review of {} in run #{}",
                t.title, t.number
            ))
            .self_start()
            .py(px(6.))
            .px(px(4.))
            .rounded(px(6.))
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .on_press(move || t.look_at_change())
            .child(
                text("Look at the change")
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::accent_text()),
            ),
    )
    .into_element()
}

/// A file a review shows: its path, and how many lines it gained and lost. A path too long for
/// the row is cut in its middle, so the file's name still shows, and the counts stay whole.
fn review_file_row(path: &str, additions: u64, deletions: u64) -> impl IntoElement + use<> {
    view()
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(7.0))
        .bg(palette::subtle_surface_bg())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            text(path.to_owned())
                .shrink_and_truncate_middle()
                .app_class("font-mono")
                .text_size(px(12.0))
                .text_color(palette::text_primary()),
        )
        .child(
            view()
                .flex_shrink_0()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(format!("+{additions}"))
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .tabular_nums()
                        .text_color(palette::diff_add_text()),
                )
                .child(
                    text(format!("-{deletions}"))
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .tabular_nums()
                        .text_color(palette::diff_del_text()),
                ),
        )
}

/// A button that answers a review: the main one filled, the others outlined.
fn review_answer_button<M>(
    test_id: &str,
    label: &str,
    main: bool,
    blocked: impl IntoProp<bool, M>,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let button = button()
        .test_id(test_id)
        .accessibility_label(label.to_owned())
        .disabled(blocked)
        .disabled_style(|s| s.opacity(0.5))
        .on_press(on_press)
        .h(px(34.0))
        .rounded(px(8.0))
        .items_center()
        .justify_center();
    if main {
        button
            .px(px(16.0))
            .bg(palette::nav_active_bg())
            .active(|s| s.opacity(0.85))
            .child(
                text(label.to_owned())
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::nav_active_fg()),
            )
    } else {
        button
            .px(px(14.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .child(
                text(label.to_owned())
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            )
    }
}

// --- Loop Exhausted Detail --------------------------------------------------------------

fn mcp_problem_detail_section(
    req: &AttentionRequest,
    detail: &factory_config::inbox::McpProblemDetail,
) -> impl IntoElement {
    let mut actions = view().flex_row().flex_wrap().items_center().gap(px(10.0));
    if let Some(label) = detail.problem.fix.button_label() {
        actions = actions.child(
            button()
                .test_id("inbox-mcp-fix")
                .accessibility_label(label)
                .on_press(store::inbox_fix_setup_item)
                .h(px(34.0))
                .px(px(16.0))
                .rounded(px(8.0))
                .bg(palette::nav_active_bg())
                .items_center()
                .justify_center()
                .active(|s| s.opacity(0.85))
                .child(
                    text(label)
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        );
    }
    actions = actions.child(
        button()
            .test_id("inbox-mcp-dismiss")
            .accessibility_label("Dismiss")
            .on_press(store::inbox_dismiss_setup_item)
            .h(px(34.0))
            .px(px(16.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .items_center()
            .justify_center()
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .child(
                text("Dismiss")
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            ),
    );
    view()
        .gap(px(14.0))
        .child(factory_ui_common::mcp::mcp_problem_banner(
            detail.problem.clone(),
            Some(req.project_name.clone()),
        ))
        .child(
            text(if detail.stopped_work {
                "Project MCP servers should work for every developer, so the work that needed this one stopped. It clears from the Inbox once the server starts."
            } else {
                "The agent ran without this server. It clears from the Inbox once the server starts."
            })
            .text_size(px(12.0))
            .text_color(palette::text_muted()),
        )
        .child(actions)
}

/// A workflow run held before a step (BRUK-105): why, with a way to the run, where it can be
/// resumed or restarted, and Stop Run.
fn run_held_detail_section(detail: &factory_config::RunHeldDetail) -> impl IntoElement {
    let run_id = detail.run_id.clone();
    let stop_id = detail.run_id.clone();
    let actions = view()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(
            button()
                .test_id("inbox-held-open-run")
                .accessibility_label("Open Run")
                .on_press(move || store::open_held_run(&run_id))
                .h(px(34.0))
                .px(px(16.0))
                .rounded(px(8.0))
                .bg(palette::nav_active_bg())
                .items_center()
                .justify_center()
                .active(|s| s.opacity(0.85))
                .child(
                    text("Open Run")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        )
        .child(
            button()
                .test_id("inbox-held-stop-run")
                .accessibility_label("Stop Run")
                .on_press(move || {
                    store::stop_held_run(&stop_id);
                })
                .h(px(34.0))
                .px(px(14.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::pill_error_bg()))
                .child(
                    text("Stop Run")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::destructive_text()),
                ),
        );
    view()
        .gap(px(14.0))
        .child(
            view()
                .test_id("inbox-held-run")
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(icons::alert_circle(palette::pill_warning_text()))
                .child(
                    text(detail.state_label.clone())
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_warning_text()),
                ),
        )
        .child(
            text(detail.message.clone())
                .selectable(true)
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
        .child(
            text("It goes on from where it stopped once you resume it, with its finished steps and worktree as they were.")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
        .child(actions)
}

fn stopped_module_section(req: &AttentionRequest) -> impl IntoElement {
    use factory_ui_common::settings_form::{primary_button, secondary_button};

    let restart = req.primary_action_label();
    view()
        .gap(px(14.0))
        .child(
            text("Restarting the module won’t repeat interrupted work. Check what completed before trying it again.")
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
        .child(
            view().flex_row().flex_wrap().items_center().gap(px(10.0))
                .child(
                    primary_button(restart.to_owned(), store::inbox_fix_setup_item)
                        .accessibility_label(restart.to_owned())
                        .test_id("inbox-module-restart")
                        .disabled(|| store::modules_page().package_busy),
                )
                .child(
                    secondary_button("Dismiss".into(), store::inbox_dismiss_setup_item)
                        .accessibility_label("Dismiss")
                        .test_id("inbox-module-dismiss"),
                ),
        )
}

/// What a module posted (BRUK-143): its title, body and tone as the module's own notice, with
/// its action (an agent's settings page or an `https://` page) and Dismiss.
fn module_notice_detail_section(detail: &factory_config::ModuleNoticeDetail) -> impl IntoElement {
    let notification = &detail.notification;
    let notice = Notice::new(
        "module-notice",
        notification.tone,
        notification.title.clone(),
        notification.body.clone(),
    );
    let mut actions = view().flex_row().flex_wrap().items_center().gap(px(10.0));
    if let Some(action) = &notification.action {
        actions = actions.child(
            button()
                .test_id("inbox-module-action")
                .accessibility_label(action.label.clone())
                .on_press(store::inbox_fix_setup_item)
                .h(px(34.0))
                .px(px(16.0))
                .rounded(px(8.0))
                .bg(palette::nav_active_bg())
                .items_center()
                .justify_center()
                .active(|s| s.opacity(0.85))
                .child(
                    text(action.label.clone())
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        );
    }
    actions = actions.child(
        button()
            .test_id("inbox-module-dismiss")
            .accessibility_label("Dismiss")
            .on_press(store::inbox_dismiss_setup_item)
            .h(px(34.0))
            .px(px(16.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .items_center()
            .justify_center()
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .child(
                text("Dismiss")
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            ),
    );
    view()
        .gap(px(14.0))
        .child(factory_ui_common::settings_form::notice_banner(
            &notice,
            "inbox-module-notice",
        ))
        .child(actions)
}

/// What moving the agents to their modules means for each one, with a way to their settings.
fn agents_moved_detail_section(detail: &factory_config::AgentsMovedDetail) -> impl IntoElement {
    let mut notes = view().gap(px(8.0));
    for note in &detail.notes {
        notes = notes.child(
            view()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .child(
                    text("\u{2022}")
                        .text_size(px(12.5))
                        .text_color(palette::text_muted()),
                )
                .child(
                    text(note.clone())
                        .flex_1()
                        .selectable(true)
                        .text_size(px(12.5))
                        .text_color(palette::text_primary()),
                ),
        );
    }
    let actions = view()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(
            button()
                .test_id("inbox-agents-moved-open-settings")
                .accessibility_label("Open Settings")
                .on_press(store::inbox_fix_setup_item)
                .h(px(34.0))
                .px(px(16.0))
                .rounded(px(8.0))
                .bg(palette::nav_active_bg())
                .items_center()
                .justify_center()
                .active(|s| s.opacity(0.85))
                .child(
                    text("Open Settings")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        )
        .child(
            button()
                .test_id("inbox-agents-moved-dismiss")
                .accessibility_label("Dismiss")
                .on_press(store::inbox_dismiss_setup_item)
                .h(px(34.0))
                .px(px(16.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text("Dismiss")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        );
    view().gap(px(14.0)).child(notes).child(actions)
}

fn secret_problem_detail_section(
    req: &AttentionRequest,
    detail: &factory_config::SecretProblemDetail,
) -> impl IntoElement {
    let mut actions = view().flex_row().flex_wrap().items_center().gap(px(10.0));
    if let Some(label) = detail.problem.fix.button_label() {
        actions = actions.child(
            button()
                .test_id("inbox-secret-fix")
                .accessibility_label(label)
                .on_press(store::inbox_fix_setup_item)
                .h(px(34.0))
                .px(px(16.0))
                .rounded(px(8.0))
                .bg(palette::nav_active_bg())
                .items_center()
                .justify_center()
                .active(|s| s.opacity(0.85))
                .child(
                    text(label)
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        );
    }
    actions = actions.child(
        button()
            .test_id("inbox-secret-dismiss")
            .accessibility_label("Dismiss")
            .on_press(store::inbox_dismiss_setup_item)
            .h(px(34.0))
            .px(px(16.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .items_center()
            .justify_center()
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .child(
                text("Dismiss")
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            ),
    );
    view()
        .gap(px(14.0))
        .child(factory_ui_common::secrets::secret_problem_banner(
            detail.problem.clone(),
            Some(req.project_name.clone()),
        ))
        .child(
            text(if detail.stopped_work {
                "Work stopped until this secret issue is resolved."
            } else {
                "Review this secret setup notice and resolve or dismiss it."
            })
            .text_size(px(12.0))
            .text_color(palette::text_muted()),
        )
        .child(actions)
}

fn loop_exhausted_detail_section(
    req: &AttentionRequest,
    detail: &LoopExhaustedDetail,
) -> impl IntoElement {
    let mut attempts_col = view().gap(px(6.0));
    for attempt in &detail.attempts {
        attempts_col = attempts_col.child(
            view()
                .px(px(11.0))
                .py(px(7.0))
                .rounded(px(7.0))
                .bg(palette::subtle_surface_bg())
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    text(format!("Attempt {}", attempt.attempt))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .tabular_nums()
                        .text_color(if attempt.failed {
                            palette::destructive_text()
                        } else {
                            palette::success_text()
                        }),
                )
                .child(
                    text(attempt.summary.clone())
                        .flex_1()
                        .text_size(px(12.0))
                        .text_color(palette::text_secondary()),
                ),
        );
    }

    let failure_card = view()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(
            view()
                .px(px(14.0))
                .py(px(9.0))
                .bg(palette::pill_error_bg())
                .border_b_1()
                .border_color(palette::border_color())
                .child(
                    text(format!(
                        "Last failure ({} of {} attempts)",
                        detail.attempts_used, detail.max_attempts
                    ))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::pill_error_text()),
                ),
        )
        .child(
            view()
                .p(px(14.0))
                .gap(px(12.0))
                .child(
                    text(detail.last_error.clone())
                        .app_class("font-mono")
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                )
                .child(attempts_col),
        );

    let actions = view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            button()
                .test_id("inbox-grant-attempts")
                .accessibility_label("Grant 3 More Attempts")
                .on_press(store::inbox_grant_more_attempts)
                .h(px(34.0))
                .px(px(16.0))
                .rounded(px(8.0))
                .bg(palette::nav_active_bg())
                .items_center()
                .justify_center()
                .active(|s| s.opacity(0.85))
                .child(
                    text("Grant 3 More Attempts")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        )
        .child(
            button()
                .test_id("inbox-stop-loop-run")
                .accessibility_label("Stop Run")
                .on_press(store::inbox_stop_exhausted_run)
                .h(px(34.0))
                .px(px(16.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::pill_error_bg()))
                .child(
                    text("Stop Run")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::destructive_text()),
                ),
        );

    view()
        .gap(px(16.0))
        .child(failure_card)
        .child(actions)
        .child(note_to_agent_section(
            "(guidance for next attempt, optional)",
            &req.note_placeholder,
        ))
}

// --- Shared Note Input, Waiting Rules, Footer Bars --------------------------------------

fn note_to_agent_section(hint: &str, placeholder: &str) -> impl IntoElement {
    view()
        .gap(px(6.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(
                    text("Note to the agent")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(hint.to_owned())
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(
            input("Note to the agent")
                .test_id("inbox-note-input")
                .placeholder(placeholder.to_owned())
                .value(store::inbox_note_draft)
                .on_change(|next: &str| store::set_inbox_note_draft(next.to_owned()))
                .h(px(36.0))
                .px(px(12.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::field_border())
                .bg(palette::control_bg())
                .text_size(px(13.0))
                .text_color(palette::text_primary()),
        )
}

fn waiting_rules_panel(trigger: ElementRef) -> impl IntoElement {
    let rules = store::inbox_state().waiting_rules;
    view()
        .flex_shrink_0()
        .mx(px(20.0))
        .mb(px(10.0))
        .p(px(14.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::subtle_surface_bg())
        .gap(px(6.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("Waiting rules")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    button()
                        .test_id("inbox-waiting-rules-close")
                        .accessibility_label("Close Waiting rules")
                        .on_press(move || { trigger.focus(); store::toggle_inbox_waiting_rules(); })
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(5.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::sidebar_hover_bg()))
                        .child(icons::close_x(palette::text_muted())),
                ),
        )
        .child(
            text(format!(
                "• Menu bar badge turns orange and sends a silent reminder after {} min.",
                rules.reminder_after_minutes
            ))
            .text_size(px(12.0))
            .text_color(palette::text_secondary()),
        )
        .child(
            text(format!(
                "• Unanswered permissions auto-deny after {} min; questions let the agent decide after {} min.",
                rules.permission_timeout_minutes, rules.question_timeout_minutes
            ))
            .text_size(px(12.0))
            .text_color(palette::text_secondary()),
        )
        .child(
            text(if rules.review_waits_indefinitely {
                "• Review gates never auto-approve and wait until you respond."
            } else {
                "• Review gates follow the default timeout."
            })
            .text_size(px(12.0))
            .text_color(palette::text_secondary()),
        )
}

/// What happens if nobody answers, and Waiting rules. A long message wraps, and the bar grows
/// taller for it, so Waiting rules stays beside it.
fn detail_timeout_bar(timeout_footer: &str, trigger: ElementRef) -> impl IntoElement {
    view()
        .test_id("inbox-timeout-bar")
        .min_h(px(40.0))
        .flex_shrink_0()
        .px(px(22.0))
        .py(px(8.0))
        .border_t_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .child(icons::clock_progress(13.5, palette::text_muted()))
                .child(
                    text(timeout_footer.to_owned())
                        .test_id("inbox-timeout-text")
                        .shrink_and_wrap()
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(
            button()
                .test_id("inbox-waiting-rules-btn")
                .element_ref(&trigger)
                .expanded(|| Some(store::inbox_waiting_rules_open()))
                .accessibility_label("Waiting rules")
                .on_press(store::toggle_inbox_waiting_rules)
                .flex_shrink_0()
                .px(px(4.0))
                .py(px(2.0))
                .active(|s| s.opacity(0.75))
                .child(
                    text("Waiting rules")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::link_blue()),
                ),
        )
}

fn inbox_shortcut_footer() -> impl IntoElement {
    view()
        .h(px(32.0))
        .flex_shrink_0()
        .px(px(14.0))
        .bg(palette::header_bg())
        .border_t_1()
        .border_color(palette::border_color())
        .flex_row()
        .items_center()
        .gap(px(16.0))
        .child(shortcut_hint("↑↓", "Move between requests"))
        .child(shortcut_hint("⌘↩", "Primary answer"))
        .child(shortcut_hint("⌥⌘↩", "Allow for this run"))
        .child(shortcut_hint("⌘⌫", "Deny"))
        .child(shortcut_hint("E", "Edit before allowing"))
        .child(shortcut_hint("O", "Open run"))
}

fn shortcut_hint(keys: &'static str, label: &'static str) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
            view()
                .px(px(5.5))
                .py(px(1.5))
                .rounded(px(4.5))
                .border_1()
                .border_color(palette::inbox_keycap_border())
                .bg(palette::inbox_keycap_bg())
                .child(
                    text(keys)
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(
            text(label)
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
}
