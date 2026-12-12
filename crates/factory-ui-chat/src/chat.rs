//! Chats: free-form conversations with a project's agents, beside its workflows.
//!
//! The project's chats are listed on the left; the open chat's transcript (Markdown replies,
//! tool calls, notices) sits over a composer on the right, with an optional panel showing how
//! the agent's context window is filled. A new chat picks its provider, agent, access, and
//! where it works (the checkout or a worktree of its own) before the first message. Return
//! sends; Shift+Return adds a line. Files (screenshots, logs, any binary) attach by dropping
//! them on the chat, pasting them into the composer, or the paper clip button.

use std::collections::BTreeSet;

use factory_chat::{
    ChatAttachment, ChatContextKind, ChatContextUsage, ChatEntry, ChatGitStatus, ChatNoticeTone,
    ChatSessionSummary, ChatSubagentRun, ChatToolStatus, ChatWorkspace, ChatWorktree, format_bytes,
};
use factory_storage::format_tokens;
use factory_types::{
    AgentProviderId, DiffFileChange, DiffLineKind, ProjectSandboxMode, SubagentStatus,
    SubagentWait, current_unix_seconds, format_cost_cents,
};
use nsh_base::{
    SelectEvent, SelectItem, SelectValue, TextViewPart, TextViewParts, button, input, select,
    text_view,
    text_view::{MarkdownOptions, TextViewLinks},
    tooltip,
};
use nsh_core::prelude::*;

use factory_store::{
    self as store, self, ActiveChatChanges, ActiveChatContext, ActiveChatMeta, ChatEntryRow,
    PendingChatAttachment,
};
use factory_ui_kit::{
    icons,
    long_text::{TextInRow, mono_block, paragraphs, wrapping_mono_block},
    palette,
};

const LIST_WIDTH: f32 = 252.0;
const TRANSCRIPT_MAX_WIDTH: f32 = 780.0;
const NEW_CHAT_SETUP_MAX_WIDTH: f32 = 580.0;
const NO_AGENT_VALUE: &str = "__no_agent__";
const DEFAULT_MODEL_VALUE: &str = "__default_model__";
const DEFAULT_EFFORT_VALUE: &str = "__default_effort__";
/// How close to the end the transcript must be scrolled to keep following new text.
const FOLLOW_THRESHOLD: f32 = 56.0;
const CONTEXT_PANEL_WIDTH: f32 = 300.0;
const CHANGES_PANEL_WIDTH: f32 = 380.0;
/// Items of a context group listed before "+N more".
const CONTEXT_GROUP_SHOWN: usize = 8;
/// The widest the header's worktree button grows with its branch name.
const WORKTREE_BUTTON_MAX_WIDTH: f32 = 220.0;
/// The narrowest the header's worktree button gets in a header short of room: its branch icon and
/// an ellipsis (BRUK-239).
const WORKTREE_BUTTON_MIN_WIDTH: f32 = 48.0;
/// The share of a header's missing room that what gives way first takes, against 1 for the rest:
/// a view gives up room in proportion to this times its width, so the others give up hardly any
/// until it's as narrow as it gets (BRUK-239).
const GIVES_WAY_FIRST: f32 = 1000.0;

/// The Chats canvas for the selected project.
pub fn chat_view() -> impl IntoElement {
    let draft = signal(String::new());
    let active_id = computed(store::active_chat_id);
    // A file drag is over the conversation.
    let dragging = signal(false);

    view()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .flex_row()
        .bg(palette::canvas_bg())
        .child(chat_list_panel(active_id))
        .child(
            view()
                .test_id("chat-drop-zone")
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .on_file_drag_enter(move || {
                    dragging.set(store::selected_project_id().is_some());
                })
                .on_file_drag_leave(move || dragging.set(false))
                .on_file_drop(move |event: &FileDropEvent| {
                    dragging.set(false);
                    if store::selected_project_id().is_some() {
                        store::add_chat_attachment_uris(&event.uris);
                    }
                })
                .child(dynamic(move || match active_id.get() {
                    Some(_) => chat_conversation(draft).into_element(),
                    None => {
                        // The Model picker's list is open: the composer opens it too, to pick
                        // another model for one the agent doesn't offer (BRUK-266).
                        let picking_model = signal(false);
                        view()
                            .flex_1()
                            .min_h(px(0.0))
                            .child(new_chat_intro(picking_model))
                            .child(when(
                                || store::selected_project_id().is_some(),
                                move || chat_composer(draft, move || picking_model.set(true)),
                            ))
                            .into_element()
                    }
                }))
                .child(when(move || dragging.get(), drop_overlay)),
        )
}

/// Covers the conversation while files are dragged over it.
fn drop_overlay() -> impl IntoElement {
    view()
        .absolute()
        .top(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .left(px(0.0))
        .pointer_events(PointerEvents::None)
        .p(px(14.0))
        .child(
            view()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .rounded(px(14.0))
                .border_2()
                .border_dashed()
                .border_color(palette::link_blue())
                .bg(palette::card_selected_bg())
                .opacity(0.94)
                .child(icons::paperclip(palette::link_blue()))
                .child(
                    text("Drop files to attach them")
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text("Images go to the agent to look at; other files are passed by path.")
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        )
}

// --- Chat list --------------------------------------------------------------------------

fn chat_list_panel(active_id: Memo<Option<String>>) -> impl IntoElement {
    let summaries = computed(|| {
        store::selected_project_id()
            .map(store::chat_summaries_for_project)
            .unwrap_or_default()
    });
    let archived = computed(|| {
        store::selected_project_id()
            .map(store::archived_chat_summaries_for_project)
            .unwrap_or_default()
    });

    view()
        .w(px(LIST_WIDTH))
        .flex_shrink_0()
        .min_h(px(0.0))
        .border_r_1()
        .border_color(palette::border_color())
        .bg(palette::header_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(14.0))
                .pt(px(14.0))
                .pb(px(10.0))
                .child(
                    text(move || {
                        let count = summaries.get().len();
                        if count == 0 {
                            "Chats".to_owned()
                        } else {
                            format!("Chats · {count}")
                        }
                    })
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_secondary()),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(when(
                            store::can_prune_merged_worktrees,
                            prune_worktrees_button,
                        ))
                        .child(
                            button()
                                .test_id("chat-new-btn")
                                .accessibility_label("New chat")
                                .on_press(store::start_new_chat)
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .px(px(9.0))
                                .py(px(4.5))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(move || {
                                    if active_id.get().is_none() {
                                        palette::card_selected_bg()
                                    } else {
                                        palette::control_bg()
                                    }
                                })
                                .hover(|s| s.bg(palette::subtle_surface_bg()))
                                .active(|s| s.opacity(0.8))
                                .child(icons::plus(palette::text_secondary()))
                                .child(
                                    text("New chat")
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_primary()),
                                ),
                        ),
                ),
        )
        .child(
            scroll().flex_1().min_h(px(0.0)).child(
                view()
                    .px(px(8.0))
                    .pb(px(12.0))
                    .gap(px(2.0))
                    .child(when(
                        move || summaries.get().is_empty(),
                        || {
                            view().px(px(8.0)).pt(px(4.0)).child(
                                text("No chats yet. Ask an agent about this project, or have it make a change.")
                                    .text_size(px(11.5))
                                    .text_color(palette::text_muted()),
                            )
                        },
                    ))
                    .child(each(
                        move || summaries.get(),
                        |chat: &ChatSessionSummary| chat.id.clone(),
                        move |chat, _| chat_list_row(chat, active_id),
                    ))
                    .child(when(
                        move || !archived.get().is_empty(),
                        move || archived_chats_section(archived, active_id),
                    )),
            ),
        )
}

/// Removes the worktrees of the project's chats whose branches merged, deletes those branches,
/// and archives those chats (`store::prune_merged_worktrees`).
fn prune_worktrees_button() -> impl IntoElement {
    let tooltip = view()
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(6.0))
        .bg(palette::card_bg())
        .border_1()
        .border_color(palette::border_color())
        .child(
            text("Prune Merged Worktrees")
                .text_size(px(11.5))
                .text_color(palette::text_primary()),
        );
    view().tooltip(tooltip).child(
        button()
            .test_id("chat-prune-worktrees")
            .accessibility_label("Prune Merged Worktrees")
            .disabled(store::pruning_merged_worktrees)
            .on_press(store::prune_merged_worktrees)
            .w(px(26.0))
            .h(px(26.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .items_center()
            .justify_center()
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .active(|s| s.opacity(0.8))
            .disabled_style(|s| s.opacity(0.5))
            .child(icons::git_branch(palette::text_secondary())),
    )
}

/// The project's archived chats, folded away under their count; unfolded while one is open,
/// unless folded by hand while it's open.
fn archived_chats_section(
    archived: Memo<Vec<ChatSessionSummary>>,
    active_id: Memo<Option<String>>,
) -> impl IntoElement {
    let unfolded = signal(false);
    // The archived chat that was open when the section was folded by hand.
    let folded_over = signal(None::<String>);
    let viewing_archived = move || {
        active_id.with(|active| {
            active
                .clone()
                .filter(|id| archived.with(|chats| chats.iter().any(|chat| &chat.id == id)))
        })
    };
    let open = move || {
        archived_section_open(
            unfolded.get(),
            viewing_archived().as_deref(),
            folded_over.get().as_deref(),
        )
    };

    view()
        .pt(px(10.0))
        .gap(px(2.0))
        .child(
            button()
                .test_id("chat-archived-toggle")
                .accessibility_label("Archived chats")
                .on_press(move || {
                    let (now_unfolded, now_folded_over) = press_archived_toggle(
                        unfolded.get_untracked(),
                        viewing_archived(),
                        folded_over.get_untracked().as_deref(),
                    );
                    unfolded.set(now_unfolded);
                    folded_over.set(now_folded_over);
                })
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(7.0))
                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                .child(dynamic(move || {
                    if open() {
                        icons::chevron_down(palette::text_muted()).into_element()
                    } else {
                        icons::chevron_right(palette::text_muted()).into_element()
                    }
                }))
                .child(
                    text(move || format!("Archived · {}", archived.get().len()))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_muted()),
                ),
        )
        .child(when(open, move || {
            view().gap(px(2.0)).opacity(0.8).child(each(
                move || archived.get(),
                |chat: &ChatSessionSummary| chat.id.clone(),
                move |chat, _| chat_list_row(chat, active_id),
            ))
        }))
}

/// Whether the archived chats show: unfolded by hand, or one of them is open and the section
/// wasn't folded while it was.
fn archived_section_open(unfolded: bool, viewing: Option<&str>, folded_over: Option<&str>) -> bool {
    unfolded || viewing.is_some_and(|id| folded_over != Some(id))
}

/// Pressing the Archived toggle flips whether the section shows: it returns whether it's then
/// unfolded by hand, and the open archived chat it was folded over, if any.
fn press_archived_toggle(
    unfolded: bool,
    viewing: Option<String>,
    folded_over: Option<&str>,
) -> (bool, Option<String>) {
    if archived_section_open(unfolded, viewing.as_deref(), folded_over) {
        (false, viewing)
    } else {
        (true, None)
    }
}

fn chat_list_row(
    chat: ReadSignal<ChatSessionSummary>,
    active_id: Memo<Option<String>>,
) -> impl IntoElement {
    let id = chat.get_untracked().id;
    let row_id = id.clone();
    let is_active = move || active_id.get().as_deref() == Some(row_id.as_str());
    let is_active_bg = is_active.clone();
    // Frozen, or needing its agent signed in (BRUK-104).
    let lock = computed(move || store::chat_summary_lock(&chat.get()));
    let lock_id = format!("chat-row-{id}-locked");

    button()
        .test_id(&format!("chat-row-{id}"))
        .accessibility_label(move || Some(SharedString::from(chat.get().title)))
        .on_press(move || store::select_chat(&id))
        .rounded(px(8.0))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .px(px(10.0))
                .py(px(8.0))
                .gap(px(3.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(move || {
                    if is_active_bg() {
                        palette::card_selected_border()
                    } else {
                        AdaptiveColor::TRANSPARENT
                    }
                })
                .bg(move || {
                    if is_active() {
                        palette::card_selected_bg()
                    } else {
                        AdaptiveColor::TRANSPARENT
                    }
                })
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(when(
                            move || chat.get().status.is_running(),
                            || {
                                view()
                                    .w(px(6.5))
                                    .h(px(6.5))
                                    .rounded_full()
                                    .bg(palette::link_blue())
                            },
                        ))
                        .child(
                            text(move || chat.get().title)
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        )
                        .child(dynamic(move || match lock.get() {
                            Some(lock) => lock_badge(&lock_id, &lock, true).into_element(),
                            None => view().into_element(),
                        }))
                        .child(
                            text(move || relative_time(chat.get().updated_at))
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .tabular_nums()
                                .text_color(palette::text_muted()),
                        ),
                )
                .child(
                    text(move || {
                        let chat = chat.get();
                        if chat.status.is_running() {
                            format!("{} · working…", chat.agent_label)
                        } else if chat.preview.is_empty() {
                            chat.agent_label
                        } else {
                            format!("{} · {}", chat.agent_label, chat.preview)
                        }
                    })
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(palette::text_muted()),
                ),
        )
}

/// Says a chat is frozen or needs its agent signed in, as its row in the chat list and its header
/// show it, in the warning colors so it stands out as much either way.
fn lock_badge(test_id: &str, lock: &store::ChatLock, compact: bool) -> impl IntoElement {
    let (px_x, py_y, size) = if compact {
        (6.0, 1.5, 10.0)
    } else {
        (8.0, 3.5, 11.0)
    };
    view()
        .test_id(test_id)
        .flex_shrink_0()
        .px(px(px_x))
        .py(px(py_y))
        .rounded(px(6.0))
        .border_1()
        .border_color(palette::pill_warning_border())
        .bg(palette::pill_warning_bg())
        .child(
            text(lock.label())
                .text_size(px(size))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::pill_warning_text()),
        )
}

/// "now", "5m", "3h", "2d" since a unix timestamp.
fn relative_time(at: i64) -> String {
    relative_time_at(at, current_unix_seconds())
}

/// [`relative_time`] as of `now`, a unix timestamp.
fn relative_time_at(at: i64, now: i64) -> String {
    let elapsed = now.saturating_sub(at).max(0);
    match elapsed {
        0..60 => "now".to_owned(),
        60..3600 => format!("{}m", elapsed / 60),
        3600..86_400 => format!("{}h", elapsed / 3600),
        _ => format!("{}d", elapsed / 86_400),
    }
}

// --- New chat ---------------------------------------------------------------------------

fn new_chat_intro(picking_model: Signal<bool>) -> impl IntoElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .items_center()
        .justify_center()
        .px(px(28.0))
        .py(px(16.0))
        .gap(px(10.0))
        .child(icons::chat_bubbles(28.0, palette::text_muted()))
        .child(
            text(move || match store::selected_project() {
                Some(project) => format!("Chat with an agent in {}", project.name),
                None => "Select a project to start a chat".to_owned(),
            })
            .text_size(px(17.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_primary()),
        )
        .child(
            text("Ask about the code, plan a change, or have the agent make it. Each chat keeps its own conversation; workflows stay for repeatable runs.")
                .max_w(px(470.0))
                .text_center()
                .text_size(px(12.5))
                .text_color(palette::text_muted()),
        )
        .child(when(
            || store::selected_project_id().is_some(),
            move || new_chat_setup_panel(picking_model),
        ))
}

fn new_chat_setup_panel(picking_model: Signal<bool>) -> impl IntoElement {
    view()
        .w_full()
        .max_w(px(NEW_CHAT_SETUP_MAX_WIDTH))
        .pt(px(6.0))
        .gap(px(10.0))
        .child(provider_and_model_card(picking_model))
        .child(workspace_and_access_card())
        .child(agent_card())
}

fn setup_section_heading(label: &'static str) -> impl IntoElement {
    text(label)
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette::text_muted())
}

fn setup_field_label(label: &'static str) -> impl IntoElement {
    text(label)
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette::text_muted())
}

fn provider_and_model_card(picking_model: Signal<bool>) -> impl IntoElement {
    // Only agents that offer effort levels get the picker. Read on its own, so that picking a model
    // leaves the Model picker it was picked in, which closes its list.
    let has_effort = computed(|| !store::chat_effort_options().is_empty());
    view()
        .test_id("chat-new-provider-group")
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(
            view()
                .px(px(14.0))
                .py(px(12.0))
                .gap(px(8.0))
                .child(setup_section_heading("PROVIDER"))
                .child(provider_radio_group()),
        )
        .child(
            view()
                .px(px(14.0))
                .py(px(11.0))
                .border_t_1()
                .border_color(palette::divider_color())
                .bg(palette::card_inset_bg())
                .child(dynamic(move || {
                    if has_effort.get() {
                        view()
                            .flex_row()
                            .items_start()
                            .gap(px(10.0))
                            .child(
                                view()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .gap(px(4.0))
                                    .child(setup_field_label("Model"))
                                    .child(model_picker(picking_model)),
                            )
                            .child(
                                view()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .gap(px(4.0))
                                    .child(setup_field_label("Effort"))
                                    .child(effort_picker()),
                            )
                            .into_element()
                    } else {
                        view()
                            .gap(px(4.0))
                            .child(setup_field_label("Model"))
                            .child(model_picker(picking_model))
                            .into_element()
                    }
                })),
        )
}

fn provider_radio_group() -> impl IntoElement {
    view().test_id("chat-new-provider").child(dynamic(|| {
        let providers = store::chat_provider_options();
        if providers.is_empty() {
            // No agent added says where to add one; every added agent's module turned off, where
            // to turn one on.
            let reason = store::chat_no_agent().unwrap_or(store::NoChatAgent::NoneAdded);
            let (button_id, label, open): (&str, &str, fn()) = match reason {
                store::NoChatAgent::NoneAdded => (
                    "chat-new-add-agent",
                    "Add an Agent",
                    store::open_providers_preferences,
                ),
                store::NoChatAgent::ModulesOff(_) => (
                    "chat-new-open-modules",
                    "Open Modules",
                    store::open_modules_preferences,
                ),
            };
            return view()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    text(format!("{}.", reason.message()))
                        .test_id("chat-new-no-agents")
                        .flex_1()
                        .text_size(px(12.5))
                        .text_color(palette::text_muted()),
                )
                .child(
                    button()
                        .test_id(button_id)
                        .accessibility_label(label)
                        .on_press(open)
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(
                            text(label)
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                )
                .into_element();
        }
        let single = providers.len() <= 1;
        let mut row = view().flex_row().items_stretch().gap(px(8.0));
        for provider in providers {
            row = row.child(provider_radio_option(provider, single));
        }
        row.into_element()
    }))
}

fn provider_radio_option(provider: AgentProviderId, single: bool) -> impl IntoElement {
    let selected = {
        let provider = provider.clone();
        computed(move || store::chat_new_provider() == provider)
    };
    let is_selected = move || selected.get();
    let is_selected_bg = is_selected;
    let is_selected_border = is_selected;
    let is_selected_badge = is_selected;
    let is_selected_text = is_selected;

    let tile = button()
        .test_id(&format!("chat-new-provider-{}", provider.as_str()))
        .accessibility_label({
            let provider = provider.clone();
            move || Some(SharedString::from(store::agent_label(&provider)))
        })
        .on_press({
            let provider = provider.clone();
            move || store::set_chat_new_provider(provider.clone())
        })
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(11.0))
        .py(px(8.5))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || {
            if is_selected_border() {
                palette::card_selected_border()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if is_selected_bg() {
                palette::card_selected_bg()
            } else {
                palette::control_bg()
            }
        })
        .hover(move |s| {
            if is_selected() {
                s
            } else {
                s.bg(palette::subtle_surface_bg())
            }
        })
        .active(|s| s.opacity(0.85))
        .child(dynamic(move || radio_circle(is_selected())))
        .child(
            view()
                .test_id(&format!("chat-new-provider-{}-badge", provider.as_str()))
                .w(px(22.0))
                .h(px(22.0))
                .rounded(px(5.5))
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .bg(move || {
                    if is_selected_badge() {
                        palette::nav_active_bg()
                    } else {
                        palette::provider_badge_bg()
                    }
                })
                .child(
                    text({
                        let provider = provider.clone();
                        move || store::agent_badge(&provider)
                    })
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || {
                        if is_selected_badge() {
                            palette::nav_active_fg()
                        } else {
                            palette::text_secondary()
                        }
                    }),
                ),
        )
        // Shrinks to the room the tile leaves it beside the radio and the badge, and a long name
        // ends with an ellipsis inside the tile (BRUK-239).
        .child(
            text({
                let provider = provider.clone();
                move || store::agent_label(&provider)
            })
            .test_id(&format!("chat-new-provider-{}-label", provider.as_str()))
            .shrink_and_truncate()
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || {
                if is_selected_text() {
                    palette::text_primary()
                } else {
                    palette::text_secondary()
                }
            }),
        );

    if single {
        tile.min_w(px(164.0)).flex_shrink(1.0)
    } else {
        tile.flex_1().min_w(px(0.0))
    }
}

fn radio_circle(selected: bool) -> impl IntoElement {
    let outer = view()
        .w(px(15.0))
        .h(px(15.0))
        .rounded_full()
        .flex_shrink_0()
        .items_center()
        .justify_center();

    if selected {
        outer.bg(palette::nav_active_bg()).child(
            view()
                .w(px(5.5))
                .h(px(5.5))
                .rounded_full()
                .bg(palette::nav_active_fg()),
        )
    } else {
        outer
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_inset_bg())
    }
}

fn workspace_and_access_card() -> impl IntoElement {
    view()
        .test_id("chat-new-workspace-group")
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .px(px(14.0))
        .py(px(11.0))
        .gap(px(8.0))
        .child(setup_section_heading("WORKSPACE & ACCESS"))
        .child(
            view()
                .flex_row()
                .items_start()
                .gap(px(10.0))
                .child(when(store::chat_worktree_available, || {
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(4.0))
                        .child(setup_field_label("Work in"))
                        .child(workspace_picker())
                }))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(4.0))
                        .child(setup_field_label("Access"))
                        .child(sandbox_field_picker(
                            "chat-new-access",
                            store::chat_new_sandbox,
                            store::set_chat_new_sandbox,
                        )),
                ),
        )
        .child(when(
            || store::chat_new_workspace() == ChatWorkspace::Worktree,
            || {
                text("The agent gets a new branch from HEAD in a folder of its own, so your checkout stays as it is.")
                    .text_size(px(11.0))
                    .text_color(palette::text_muted())
            },
        ))
}

fn agent_card() -> impl IntoElement {
    view()
        .test_id("chat-new-agent-group")
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .px(px(14.0))
        .py(px(10.0))
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(setup_section_heading("AGENT"))
                .child(
                    text("Optional persona and instructions")
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(view().w(px(220.0)).flex_shrink_0().child(agent_picker()))
}

fn workspace_picker() -> impl IntoElement {
    styled_select()
        .test_id("chat-new-workspace")
        .accessibility_label("Work in")
        .w_full()
        .items(|| {
            [ChatWorkspace::Checkout, ChatWorkspace::Worktree]
                .into_iter()
                .map(|w| SelectItem::new(w.label(), w.label()))
                .collect::<Vec<_>>()
        })
        .value(|| SelectValue::from(store::chat_new_workspace().label().to_owned()))
        .on_change(|value: &Option<SharedString>| {
            let workspace = if value.as_deref() == Some(ChatWorkspace::Worktree.label()) {
                ChatWorkspace::Worktree
            } else {
                ChatWorkspace::Checkout
            };
            store::set_chat_new_workspace(workspace);
        })
        .trigger(field_picker_trigger(|| {
            store::chat_new_workspace().label().to_owned()
        }))
}

fn field_picker_trigger(value: impl Fn() -> String + 'static) -> impl IntoElement {
    view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(value)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
        .child(icons::chevron_down(palette::text_muted()))
}

fn picker_trigger(caption: &'static str, value: impl Fn() -> String + 'static) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .h(px(28.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(caption)
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
        .child(
            text(value)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
        .child(icons::chevron_down(palette::text_muted()))
}

fn styled_select() -> nsh_base::SelectElement {
    select()
        .cover(false)
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .item_class("px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium")
}

fn agent_picker() -> impl IntoElement {
    styled_select()
        .test_id("chat-new-agent")
        .accessibility_label("Agent")
        .w_full()
        .items(|| {
            let mut items = vec![SelectItem::new(NO_AGENT_VALUE, "No agent")];
            for (reference, name) in store::chat_agent_options() {
                items.push(SelectItem::new(reference, name));
            }
            items
        })
        .value(|| {
            SelectValue::from(store::chat_new_agent().unwrap_or_else(|| NO_AGENT_VALUE.to_owned()))
        })
        .on_change(|value: &Option<SharedString>| match value.as_deref() {
            None | Some(NO_AGENT_VALUE) => store::set_chat_new_agent(None),
            Some(reference) => store::set_chat_new_agent(Some(reference.to_owned())),
        })
        .trigger(field_picker_trigger(|| {
            let selected = store::chat_new_agent();
            selected
                .and_then(|reference| {
                    store::chat_agent_options()
                        .into_iter()
                        .find(|(r, _)| *r == reference)
                        .map(|(_, name)| name)
                })
                .unwrap_or_else(|| "No agent".to_owned())
        }))
}

/// The new chat's Model picker, its list open while `picking`.
fn model_picker(picking: Signal<bool>) -> impl IntoElement {
    styled_select()
        .test_id("chat-new-model")
        .accessibility_label("Model")
        .w_full()
        .open(move || Some(picking.get()))
        .on_open_change(move |event: &SelectEvent| {
            if let SelectEvent::OpenChange(open, _) = event {
                picking.set(*open);
            }
        })
        .items(|| {
            let mut items = vec![SelectItem::new(
                DEFAULT_MODEL_VALUE,
                format!("Default ({})", store::chat_default_model_label()),
            )];
            let options = store::chat_model_options();
            // A model picked for this agent before its module listed its models stays
            // choosable. One picked for another agent is never shown here (BRUK-103).
            if let Some(current) = store::chat_new_model()
                && !options.iter().any(|(value, _)| *value == current)
            {
                items.push(SelectItem::new(current.clone(), current));
            }
            for (value, name) in options {
                items.push(SelectItem::new(value, name));
            }
            items
        })
        .value(|| {
            SelectValue::from(
                store::chat_new_model().unwrap_or_else(|| DEFAULT_MODEL_VALUE.to_owned()),
            )
        })
        .on_change(|value: &Option<SharedString>| match value.as_deref() {
            None | Some(DEFAULT_MODEL_VALUE) => store::set_chat_new_model(None),
            Some(model) => store::set_chat_new_model(Some(model.to_owned())),
        })
        .trigger(field_picker_trigger(|| match store::chat_new_model() {
            Some(model) => store::chat_model_options()
                .into_iter()
                .find(|(value, _)| *value == model)
                .map(|(_, name)| name)
                .unwrap_or(model),
            None => format!("Default ({})", store::chat_default_model_label()),
        }))
}

fn effort_picker() -> impl IntoElement {
    styled_select()
        .test_id("chat-new-effort")
        .accessibility_label("Effort")
        .w_full()
        .items(|| {
            let mut items = vec![SelectItem::new(
                DEFAULT_EFFORT_VALUE,
                format!("Default ({})", store::chat_default_effort_label()),
            )];
            for (value, name) in store::chat_effort_options() {
                items.push(SelectItem::new(value, name));
            }
            items
        })
        .value(|| {
            SelectValue::from(
                store::chat_new_effort().unwrap_or_else(|| DEFAULT_EFFORT_VALUE.to_owned()),
            )
        })
        .on_change(|value: &Option<SharedString>| match value.as_deref() {
            None | Some(DEFAULT_EFFORT_VALUE) => store::set_chat_new_effort(None),
            Some(level) => store::set_chat_new_effort(Some(level.to_owned())),
        })
        .trigger(field_picker_trigger(|| {
            store::chat_new_effort()
                .map(|level| effort_label(&level))
                .unwrap_or_else(|| {
                    let default = store::chat_default_effort_label();
                    if default == "provider default" {
                        "Default".to_owned()
                    } else {
                        format!("Default ({})", effort_label(&default))
                    }
                })
        }))
}

/// How `level` reads for the next new chat's agent: the name its settings page gives it.
fn effort_label(level: &str) -> String {
    store::effort_label(&store::chat_new_provider(), level)
}

fn sandbox_field_picker(
    test_id: &'static str,
    current: impl Fn() -> ProjectSandboxMode + Copy + 'static,
    set: impl Fn(ProjectSandboxMode) + Copy + 'static,
) -> impl IntoElement {
    styled_select()
        .test_id(test_id)
        .accessibility_label("Access")
        .w_full()
        .items(|| {
            ProjectSandboxMode::ALL
                .iter()
                .map(|mode| SelectItem::new(mode.label(), mode.label()))
                .collect::<Vec<_>>()
        })
        .value(move || SelectValue::from(current().label().to_owned()))
        .on_change(move |value: &Option<SharedString>| {
            if let Some(mode) = ProjectSandboxMode::ALL
                .iter()
                .find(|mode| Some(mode.label()) == value.as_deref())
            {
                set(*mode);
            }
        })
        .trigger(field_picker_trigger(move || current().label().to_owned()))
}

fn sandbox_picker(
    test_id: &'static str,
    current: impl Fn() -> ProjectSandboxMode + Copy + 'static,
    set: impl Fn(ProjectSandboxMode) + Copy + 'static,
) -> impl IntoElement {
    styled_select()
        .test_id(test_id)
        .accessibility_label("Access")
        .items(|| {
            ProjectSandboxMode::ALL
                .iter()
                .map(|mode| SelectItem::new(mode.label(), mode.label()))
                .collect::<Vec<_>>()
        })
        .value(move || SelectValue::from(current().label().to_owned()))
        .on_change(move |value: &Option<SharedString>| {
            if let Some(mode) = ProjectSandboxMode::ALL
                .iter()
                .find(|mode| Some(mode.label()) == value.as_deref())
            {
                set(*mode);
            }
        })
        .trigger(picker_trigger("Access", move || {
            current().label().to_owned()
        }))
}

// --- Conversation -----------------------------------------------------------------------

fn chat_conversation(draft: Signal<String>) -> impl IntoElement {
    let meta = computed(store::active_chat_meta);
    let rows = computed(store::active_chat_rows);
    // Why the chat can't be sent to, if it can't (BRUK-104): its banner stands in for the
    // composer until access is back.
    let lock = computed(store::active_chat_lock);
    // What its last turn changed in the agents' settings (BRUK-154): its banner stands in for the
    // composer until someone keeps the change or undoes it.
    let settings_change = computed(store::active_chat_settings_change);
    let collapsed_settings_files = signal(BTreeSet::<String>::new());
    // The MCP servers it starts without (BRUK-160), listed over the composer with Add Back.
    let left_out_mcp = computed(store::active_chat_left_out_mcp);
    let scroller = element_ref();
    let following = signal(true);

    // Keep the newest text in view while the user is at the end of the transcript.
    effect(move || {
        rows.with(|_| {});
        if following.get_untracked() {
            scroller.scroll_to_end(false);
        }
    });

    provide_context(
        TextViewParts::new()
            .part(TextViewPart::Root, |s| s.text_size(px(13.0)))
            .part(TextViewPart::CodeBlock, |s| s.text_size(px(12.0))),
    );

    view()
        .flex_1()
        .min_h(px(0.0))
        .child(chat_header(meta, lock))
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .flex_row()
                // The composer sits under the transcript, so it stays centered on it when the
                // context panel is open.
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .child(transcript(meta, rows, scroller, following))
                        .child(when(
                            move || {
                                store::selected_project_id().is_some()
                                    && meta.get().is_some_and(|m| m.archived_at.is_none())
                                    && lock.with(Option::is_none)
                                    && settings_change.with(Option::is_none)
                                    && left_out_mcp.with(Option::is_some)
                            },
                            move || left_out_mcp_strip(left_out_mcp, meta),
                        ))
                        .child(when(
                            move || {
                                store::selected_project_id().is_some()
                                    && meta.get().is_some_and(|m| m.archived_at.is_none())
                                    && lock.with(Option::is_none)
                                    && settings_change.with(Option::is_none)
                            },
                            // A chat keeps its model: one its agent stops offering locks it.
                            move || chat_composer(draft, || {}),
                        ))
                        .child(when(
                            move || {
                                meta.get().is_some_and(|m| m.archived_at.is_none())
                                    && lock.with(Option::is_none)
                                    && settings_change.with(Option::is_some)
                            },
                            move || {
                                settings_change_banner(settings_change, collapsed_settings_files)
                            },
                        ))
                        .child(when(
                            move || {
                                meta.get().is_some_and(|m| m.archived_at.is_none())
                                    && lock.with(Option::is_some)
                            },
                            move || locked_chat_banner(meta, lock),
                        ))
                        .child(when(
                            move || meta.get().is_some_and(|m| m.archived_at.is_some()),
                            move || archived_chat_banner(meta),
                        )),
                )
                .child(when(store::chat_context_open, context_panel))
                .child(when(store::chat_changes_open, changes_panel)),
        )
}

fn transcript(
    meta: Memo<Option<ActiveChatMeta>>,
    rows: Memo<Vec<ChatEntryRow>>,
    scroller: ElementRef,
    following: Signal<bool>,
) -> impl IntoElement {
    // The questions the running turn waits on, each kept as the chat changes around it (BRUK-256).
    let chat_id = computed(move || meta.with(|m| m.as_ref().map(|m| m.id.clone())));
    let prompts = computed(move || {
        let chat_id = chat_id.get().unwrap_or_default();
        store::active_chat_permission_prompts()
            .iter()
            .map(|prompt| PromptShown {
                chat_id: chat_id.clone(),
                id: prompt.id.clone(),
                question: prompt.question(),
                target: prompt
                    .command
                    .clone()
                    .or_else(|| prompt.network_host.clone())
                    .unwrap_or_else(|| prompt.title.clone()),
                is_network: prompt.network_host.is_some() && !prompt.escapes_sandbox,
                warning: prompt.warning(),
                wait: prompt.timeout_label(),
            })
            .collect::<Vec<_>>()
    });
    scroll()
        .element_ref(&scroller)
        .flex_1()
        .min_h(px(0.0))
        .on_scroll(move |event: &ScrollEvent| {
            let viewport = event.size.height.0;
            let content = event.content_size.height.0;
            let past = content - (event.offset.y.0 + viewport);
            following.set(content <= 0.0 || past <= FOLLOW_THRESHOLD);
        })
        .child(
            view()
                .items_center()
                .px(px(24.0))
                .pt(px(20.0))
                .pb(px(14.0))
                .child(
                    view()
                        .w_full()
                        .max_w(px(TRANSCRIPT_MAX_WIDTH))
                        .gap(px(14.0))
                        .child(each(
                            move || rows.get(),
                            |row: &ChatEntryRow| (row.chat_id.clone(), row.index),
                            |row, _| chat_entry_view(row),
                        ))
                        .child(view().gap(px(10.0)).child(each(
                            move || prompts.get(),
                            |prompt: &PromptShown| (prompt.chat_id.clone(), prompt.id.clone()),
                            |prompt, _| permission_prompt_card(prompt),
                        )))
                        .child(when(
                            move || {
                                let running = meta.get().is_some_and(|m| m.status.is_running());
                                let streaming = rows.with(|rows| {
                                    matches!(
                                        rows.last().map(|r| &r.entry),
                                        Some(ChatEntry::Assistant {
                                            streaming: true,
                                            ..
                                        })
                                    )
                                });
                                running && !streaming
                            },
                            move || working_indicator(meta),
                        )),
                ),
        )
}

/// The open chat's title and meta line at the left, its controls at the right. In a header too
/// narrow for all of them, the worktree's branch name gives up room first, down to the button's
/// icon, then the title and the meta line, cut with an ellipsis, so the controls stay whole and on
/// screen (BRUK-239). While a delete waits for confirmation, its question takes the room: the
/// title gives way first, then the question wraps.
fn chat_header(
    meta: Memo<Option<ActiveChatMeta>>,
    lock: Memo<Option<store::ChatLock>>,
) -> impl IntoElement {
    let confirming_delete = signal(false);
    let controls_shown =
        move || !confirming_delete.get() && meta.get().is_some_and(|m| m.archived_at.is_none());

    view()
        .test_id("chat-header")
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(22.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(palette::divider_color())
        .child(
            view()
                // As wide as its text, and the room the controls leave it.
                .flex_grow(1.0)
                .flex_shrink(move || {
                    if confirming_delete.get() {
                        GIVES_WAY_FIRST
                    } else {
                        1.0
                    }
                })
                .min_w(px(0.0))
                .mr(px(4.0))
                .gap(px(2.0))
                .child(
                    text(move || meta.get().map(|m| m.title).unwrap_or_default())
                        .truncate()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(move || meta.get().map(|m| chat_meta_line(&m)).unwrap_or_default())
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(when(
            move || !confirming_delete.get() && meta.get().is_some_and(|m| m.archived_at.is_some()),
            archived_pill,
        ))
        // The header's own children (a region adds no view), so the worktree button gives up its
        // room before the title does. While a delete waits for confirmation, its question takes
        // their room.
        .child(when(controls_shown, move || {
            [
                dynamic(move || {
                    lock.get()
                        .map(|lock| lock_badge("chat-locked-pill", &lock, false).into_element())
                }),
                dynamic(move || {
                    meta.get()
                        .and_then(|m| m.worktree)
                        .map(|worktree| worktree_button(worktree.branch, worktree.path))
                }),
                when(
                    move || meta.get().is_some_and(|m| m.is_git_repo),
                    move || changes_button(meta),
                )
                .into_element(),
                context_button(meta).into_element(),
                sandbox_picker(
                    "chat-access",
                    move || meta.get().map(|m| m.sandbox).unwrap_or_default(),
                    store::set_active_chat_sandbox,
                )
                .into_element(),
            ]
        }))
        .child(dynamic(move || {
            if confirming_delete.get() {
                let has_worktree = meta.get_untracked().is_some_and(|m| {
                    m.workspace == ChatWorkspace::Worktree && m.worktree.is_some()
                });
                view()
                    // Gives up room once the title has: its question wraps, beside Delete and
                    // Cancel, which stay whole.
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        text(if has_worktree {
                            "Delete the chat and its worktree? Uncommitted changes there are lost."
                        } else {
                            "Delete this chat?"
                        })
                        .test_id("chat-delete-question")
                        .shrink_and_wrap()
                        .text_size(px(11.5))
                        .text_color(palette::text_secondary()),
                    )
                    .child(
                        button()
                            .test_id("chat-delete-confirm")
                            .accessibility_label("Delete")
                            .on_press(move || {
                                confirming_delete.set(false);
                                if let Some(meta) = meta.get_untracked() {
                                    store::delete_chat(&meta.id);
                                }
                            })
                            .px(px(9.0))
                            .py(px(4.5))
                            .rounded(px(6.0))
                            .bg(palette::pill_error_bg())
                            .border_1()
                            .border_color(palette::pill_error_border())
                            .active(|s| s.opacity(0.8))
                            .child(
                                text("Delete")
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::pill_error_text()),
                            ),
                    )
                    .child(
                        button()
                            .test_id("chat-delete-cancel")
                            .accessibility_label("Cancel")
                            .on_press(move || confirming_delete.set(false))
                            .px(px(9.0))
                            .py(px(4.5))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(palette::subtle_surface_bg()))
                            .child(
                                text("Cancel")
                                    .text_size(px(11.5))
                                    .text_color(palette::text_secondary()),
                            ),
                    )
                    .into_element()
            } else {
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(2.0))
                    .child(when(
                        move || meta.get().is_some_and(|m| m.archived_at.is_none()),
                        move || archive_button(meta),
                    ))
                    .child(
                        button()
                            .test_id("chat-delete-btn")
                            .accessibility_label("Delete chat")
                            .on_press(move || confirming_delete.set(true))
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(7.0))
                            .items_center()
                            .justify_center()
                            .hover(|s| s.bg(palette::subtle_surface_bg()))
                            .child(icons::close_x(palette::text_muted())),
                    )
                    .into_element()
            }
        }))
}

fn archived_pill() -> impl IntoElement {
    view()
        .test_id("chat-archived-pill")
        .px(px(8.0))
        .py(px(3.5))
        .rounded(px(6.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::subtle_surface_bg())
        .child(
            text("Archived")
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
}

/// Stands in for the composer of an archived chat: why it's archived, and a way back.
fn archived_chat_banner(meta: Memo<Option<ActiveChatMeta>>) -> impl IntoElement {
    view()
        .items_center()
        .px(px(24.0))
        .pt(px(6.0))
        .pb(px(14.0))
        .child(
            view()
                .test_id("chat-archived-banner")
                .w_full()
                .max_w(px(TRANSCRIPT_MAX_WIDTH))
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .px(px(14.0))
                .py(px(11.0))
                .rounded(px(12.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_inset_bg())
                .child(
                    text(move || {
                        meta.get()
                            .map(|m| archived_note(m.archived_at, m.workspace, m.worktree.as_ref()))
                            .unwrap_or_default()
                    })
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.0))
                    .text_color(palette::text_secondary()),
                )
                .child(
                    button()
                        .test_id("chat-unarchive-btn")
                        .accessibility_label("Unarchive chat")
                        .on_press(move || {
                            if let Some(meta) = meta.get_untracked() {
                                store::unarchive_chat(&meta.id);
                            }
                        })
                        .flex_shrink_0()
                        .px(px(11.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .active(|s| s.opacity(0.8))
                        .child(
                            text("Unarchive")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                ),
        )
}

/// Stands in for the composer of a chat that is frozen or needs its agent signed in (BRUK-104):
/// why, naming the agent or the model, with what gives the chat back (adding the agent, Settings
/// › Modules, the agent's page, or Try Again for a sign-in its check can't verify, BRUK-157) and,
/// for a frozen chat, Start Fresh. A reply that was running
/// can still be stopped. It goes once access is back.
fn locked_chat_banner(
    meta: Memo<Option<ActiveChatMeta>>,
    lock: Memo<Option<store::ChatLock>>,
) -> impl IntoElement {
    let running = move || meta.get().is_some_and(|m| m.status.is_running());
    view()
        .items_center()
        .px(px(24.0))
        .pt(px(6.0))
        .pb(px(14.0))
        .child(
            view()
                .test_id("chat-locked-banner")
                .w_full()
                .max_w(px(TRANSCRIPT_MAX_WIDTH))
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .px(px(14.0))
                .py(px(11.0))
                .rounded(px(12.0))
                .border_1()
                .border_color(palette::pill_warning_border())
                .bg(palette::pill_warning_bg())
                .child(icons::alert_circle(palette::pill_warning_text()))
                .child(
                    text(move || lock.get().map(|lock| lock.message()).unwrap_or_default())
                        .test_id("chat-locked-message")
                        .flex_1()
                        .min_w(px(0.0))
                        .selectable(true)
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                )
                .child(dynamic(move || {
                    let Some(lock) = lock.get() else {
                        return view().into_element();
                    };
                    let mut actions = view().flex_row().items_center().gap(px(8.0));
                    if let Some(action) = lock.action() {
                        actions = actions.child(lock_action_button(action, meta));
                    }
                    if lock.offers_start_fresh() {
                        actions = actions.child(banner_button(
                            "chat-start-fresh",
                            "Start Fresh".to_owned(),
                            move || {
                                if let Some(meta) = meta.get_untracked() {
                                    store::start_fresh_from_chat(&meta.id);
                                }
                            },
                        ));
                    }
                    actions.into_element()
                }))
                .child(when(running, stop_button)),
        )
}

/// Over the composer of a chat that starts without some MCP servers, left out with Start Without
/// It or Leave It Out (BRUK-160): each with Add Back, which starts it again from the chat's next
/// message. Add Back waits while a reply runs.
fn left_out_mcp_strip(
    left_out: Memo<Option<store::ChatLeftOutMcp>>,
    meta: Memo<Option<ActiveChatMeta>>,
) -> impl IntoElement {
    let running = move || meta.get().is_some_and(|m| m.status.is_running());
    view().items_center().px(px(24.0)).pt(px(6.0)).child(
        view()
            .test_id("chat-left-out-mcp")
            .w_full()
            .max_w(px(TRANSCRIPT_MAX_WIDTH))
            .gap(px(6.0))
            .child(dynamic(move || {
                let Some(left_out) = left_out.get() else {
                    return view().into_element();
                };
                let mut rows = view().gap(px(6.0));
                for server in left_out.servers {
                    let chat_id = left_out.chat_id.clone();
                    let name = server.clone();
                    rows = rows.child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(12.0))
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(palette::border_color())
                            .bg(palette::subtle_surface_bg())
                            .child(
                                text(format!("This chat starts without MCP server '{server}'."))
                                    .test_id(&format!("chat-left-out-mcp-{server}"))
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .selectable(true)
                                    .text_size(px(12.0))
                                    .text_color(palette::text_secondary()),
                            )
                            .child(when(
                                move || !running(),
                                move || {
                                    let chat_id = chat_id.clone();
                                    let name = name.clone();
                                    let test_id = format!("chat-add-back-mcp-{name}");
                                    banner_button(&test_id, "Add Back".to_owned(), move || {
                                        store::add_back_chat_mcp_server(&chat_id, &name);
                                    })
                                    .into_element()
                                },
                            )),
                    );
                }
                rows.into_element()
            })),
    )
}

/// Stands in for the composer of a chat whose last turn changed the agents' settings, hooks or
/// rules (BRUK-154): which agent changed which files and how, with Keep, which lets the chat go on
/// with the change, and Undo, which puts those files back as they were before that turn.
fn settings_change_banner(
    change: Memo<Option<store::ChatSettingsChange>>,
    collapsed_files: Signal<BTreeSet<String>>,
) -> impl IntoElement {
    view()
        .items_center()
        .px(px(24.0))
        .pt(px(6.0))
        .pb(px(14.0))
        .child(
            view()
                .test_id("chat-settings-banner")
                .w_full()
                .max_w(px(TRANSCRIPT_MAX_WIDTH))
                .gap(px(10.0))
                .px(px(14.0))
                .py(px(11.0))
                .rounded(px(12.0))
                .border_1()
                .border_color(palette::pill_warning_border())
                .bg(palette::pill_warning_bg())
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .child(icons::alert_circle(palette::pill_warning_text()))
                        .child(
                            text(move || change.get().map(|c| c.message).unwrap_or_default())
                                .test_id("chat-settings-message")
                                .flex_1()
                                .min_w(px(0.0))
                                .selectable(true)
                                .text_size(px(12.0))
                                .text_color(palette::text_primary()),
                        )
                        .child(banner_button(
                            "chat-settings-keep",
                            "Keep".to_owned(),
                            move || {
                                if let Some(change) = change.get_untracked() {
                                    store::keep_chat_settings_change(&change.chat_id);
                                }
                            },
                        ))
                        .child(banner_button(
                            "chat-settings-undo",
                            "Undo".to_owned(),
                            move || {
                                if let Some(change) = change.get_untracked() {
                                    store::undo_chat_settings_change(&change.chat_id);
                                }
                            },
                        )),
                )
                .child(dynamic(move || {
                    let collapsed = collapsed_files.get();
                    let mut cards = view().gap(px(8.0));
                    for file in change.get().map(|c| c.diffs).unwrap_or_default() {
                        let folded = collapsed.contains(&file.path);
                        cards =
                            cards.child(chat_diff_file_card(&file, false, folded, collapsed_files));
                    }
                    cards.into_element()
                })),
        )
}

/// The banner button that gives a locked chat back.
fn lock_action_button(
    action: store::ChatLockAction,
    meta: Memo<Option<ActiveChatMeta>>,
) -> impl IntoElement {
    let label = action.label();
    let test_id = match &action {
        store::ChatLockAction::AddAgent(_) => "chat-locked-add-agent",
        store::ChatLockAction::OpenModules => "chat-locked-open-modules",
        store::ChatLockAction::OpenAgentPage(..) => "chat-locked-open-agent",
        store::ChatLockAction::TryAgain(_) => "chat-locked-try-again",
    };
    banner_button(test_id, label, move || take_lock_action(&action, meta))
}

/// Does what gives a locked chat back: the open one, or a new one, which has no `meta`.
fn take_lock_action(action: &store::ChatLockAction, meta: Memo<Option<ActiveChatMeta>>) {
    match action {
        store::ChatLockAction::AddAgent(provider) => store::add_agent_in_providers(provider),
        store::ChatLockAction::OpenModules => store::open_modules_preferences(),
        store::ChatLockAction::OpenAgentPage(provider, _) => store::open_agent_page(provider),
        store::ChatLockAction::TryAgain(provider) => match meta.get_untracked() {
            Some(meta) => store::try_chat_again(&meta.id),
            None => store::try_agent_again(provider),
        },
    }
}

fn banner_button(test_id: &str, label: String, on_press: impl Fn() + 'static) -> impl IntoElement {
    button()
        .test_id(test_id)
        .accessibility_label(label.clone())
        .on_press(on_press)
        .flex_shrink_0()
        .px(px(11.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

/// Archives the open chat; it stays open, read-only, until unarchived.
fn archive_button(meta: Memo<Option<ActiveChatMeta>>) -> impl IntoElement {
    button()
        .test_id("chat-archive-btn")
        .accessibility_label("Archive chat")
        .disabled(move || meta.get().is_none_or(|m| m.status.is_running()))
        .on_press(move || {
            if let Some(meta) = meta.get_untracked() {
                store::archive_chat(&meta.id);
            }
        })
        .w(px(28.0))
        .h(px(28.0))
        .rounded(px(7.0))
        .items_center()
        .justify_center()
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .disabled_style(|s| s.opacity(0.4))
        .child(icons::archive_box(palette::text_muted()))
}

fn archived_note(
    archived_at: Option<i64>,
    workspace: ChatWorkspace,
    worktree: Option<&ChatWorktree>,
) -> String {
    archived_note_at(archived_at, workspace, worktree, current_unix_seconds())
}

/// [`archived_note`] as of `now`, a unix timestamp.
fn archived_note_at(
    archived_at: Option<i64>,
    workspace: ChatWorkspace,
    worktree: Option<&ChatWorktree>,
    now: i64,
) -> String {
    let when = match archived_at.map(|at| relative_time_at(at, now)).as_deref() {
        Some("now") | None => "just now".to_owned(),
        Some(ago) => format!("{ago} ago"),
    };
    match worktree.filter(|_| workspace == ChatWorkspace::Worktree) {
        Some(worktree) if worktree.path.exists() => format!(
            "Archived {when}. Its worktree on {} stays until the branch merges and is pruned. \
             Unarchive to keep chatting.",
            worktree.branch
        ),
        Some(worktree) if worktree.pruned => format!(
            "Archived {when}: branch {} merged, so its worktree and branch were cleaned up. \
             Unarchive to keep chatting; the next message starts a new worktree.",
            worktree.branch
        ),
        // Planned for a first turn that never made it, removed outside Bruk, or pruned before
        // Bruk marked pruned worktrees.
        Some(_) => format!(
            "Archived {when}. It has no worktree now. Unarchive to keep chatting; the next \
             message makes one."
        ),
        None => format!("Archived {when}. Unarchive to keep chatting."),
    }
}

/// The chat's worktree branch; pressing it shows the folder in Finder. A long branch name ends in
/// an ellipsis inside the button's width cap, and in a header short of room the button gives up
/// room first, down to its icon and an ellipsis (BRUK-239).
fn worktree_button(branch: String, path: std::path::PathBuf) -> impl IntoElement {
    button()
        .test_id("chat-worktree-btn")
        .accessibility_label(format!("Show worktree {branch} in Finder"))
        .on_press(move || {
            let shown = path.clone();
            let answer = nsh_core::element::reveal_path(shown.clone());
            spawn(async move {
                if answer.await.is_err() {
                    store::set_status_message(format!(
                        "Could not show '{}' in Finder. Its first message creates it.",
                        shown.display()
                    ));
                }
            });
        })
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .h(px(28.0))
        .flex_shrink(GIVES_WAY_FIRST)
        .min_w(px(WORKTREE_BUTTON_MIN_WIDTH))
        .max_w(px(WORKTREE_BUTTON_MAX_WIDTH))
        .px(px(9.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .flex_shrink_0()
                .child(icons::git_branch(palette::text_muted())),
        )
        // Shrinks inside the button's width so a long branch name ends in an ellipsis.
        .child(
            text(branch)
                .flex_1()
                .shrink_and_truncate()
                .app_class("font-mono")
                .text_size(px(11.0))
                .text_color(palette::text_secondary()),
        )
}

/// Opens the context panel; shows how full the window is once a turn has measured it.
fn context_button(meta: Memo<Option<ActiveChatMeta>>) -> impl IntoElement {
    let open = computed(store::chat_context_open);
    let context = computed(move || meta.get().and_then(|m| m.context));

    button()
        .test_id("chat-context-btn")
        .accessibility_label(move || {
            Some(
                match context.get() {
                    Some((used, window)) if window > 0 => format!(
                        "Context window, {}, {}% full",
                        context_total_label(used, window),
                        (used as f64 / window as f64 * 100.0)
                            .round()
                            .clamp(0.0, 100.0)
                    ),
                    Some((used, _)) if used > 0 => {
                        format!("Context window, {}", context_total_label(used, 0))
                    }
                    _ => "Context window".to_owned(),
                }
                .into(),
            )
        })
        .on_press(store::toggle_chat_context)
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .h(px(28.0))
        .px(px(9.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(move || {
            if open.get() {
                palette::card_selected_border()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if open.get() {
                palette::card_selected_bg()
            } else {
                palette::control_bg()
            }
        })
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(dynamic(move || {
            let fraction = context
                .get()
                .filter(|(_, window)| *window > 0)
                .map(|(used, window)| (used as f32 / window as f32).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            view()
                .w(px(30.0))
                .h(px(5.0))
                .rounded_full()
                .overflow_hidden()
                .flex_row()
                .bg(palette::segmented_track_bg())
                .child(
                    view()
                        .h_full()
                        .w(relative(if fraction > 0.0 {
                            fraction.max(0.06)
                        } else {
                            0.0
                        }))
                        .bg(fullness_color(fraction)),
                )
                .into_element()
        }))
        .child(
            text(move || match context.get() {
                Some((used, window)) if window > 0 => {
                    format!("{} / {}", compact_tokens(used), compact_tokens(window))
                }
                Some((used, _)) if used > 0 => compact_tokens(used),
                _ => "Context".to_owned(),
            })
            .tabular_nums()
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_secondary()),
        )
}

/// Blue while there is room, amber past 70%, red past 90%.
fn fullness_color(fraction: f32) -> AdaptiveColor {
    if fraction >= 0.9 {
        palette::destructive_text()
    } else if fraction >= 0.7 {
        palette::warning_text()
    } else {
        palette::link_blue()
    }
}

/// "850", "17.6K", "200K", "1M", "1.5M".
fn compact_tokens(tokens: u64) -> String {
    let (value, unit) = match tokens {
        0..1_000 => return tokens.to_string(),
        1_000..1_000_000 => (tokens as f64 / 1_000.0, "K"),
        _ => (tokens as f64 / 1_000_000.0, "M"),
    };
    let digits = if value >= 100.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    };
    let digits = digits.strip_suffix(".0").unwrap_or(&digits).to_owned();
    format!("{digits}{unit}")
}

/// A slice's share of the window: "62%", "1.9%", "<0.1%".
fn window_share(tokens: u64, window: u64) -> String {
    if window == 0 {
        return String::new();
    }
    let pct = tokens as f64 / window as f64 * 100.0;
    if pct >= 10.0 {
        format!("{pct:.0}%")
    } else if pct >= 0.1 {
        format!("{pct:.1}%")
    } else if tokens > 0 {
        "<0.1%".to_owned()
    } else {
        "0%".to_owned()
    }
}

// --- Context window ---------------------------------------------------------------------

fn context_panel() -> impl IntoElement {
    let context = computed(store::active_chat_context);

    view()
        .w(px(CONTEXT_PANEL_WIDTH))
        .flex_shrink_0()
        .min_h(px(0.0))
        .border_l_1()
        .border_color(palette::divider_color())
        .bg(palette::header_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .px(px(14.0))
                .pt(px(12.0))
                .pb(px(8.0))
                .child(
                    text("Context window")
                        .flex_1()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    button()
                        .test_id("chat-context-close")
                        .accessibility_label("Hide context window")
                        .on_press(store::toggle_chat_context)
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded(px(6.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(icons::close_x(palette::text_subdued())),
                ),
        )
        .child(
            scroll().flex_1().min_h(px(0.0)).child(
                view()
                    .px(px(14.0))
                    .pb(px(16.0))
                    .gap(px(14.0))
                    .child(dynamic(move || match context.get() {
                        Some(context) => context_body(context).into_element(),
                        None => view().into_element(),
                    }))
                    .child(dynamic(move || match context.get() {
                        Some(context) => token_use_section(&context),
                        None => view().into_element(),
                    })),
            ),
        )
}

fn context_body(context: ActiveChatContext) -> AnyElement {
    let Some(usage) = context.usage.clone() else {
        let message = if !context.has_session || context.running {
            "Send a message to see how the agent's context window fills up."
        } else {
            "The agent hasn't said how full its context window is yet."
        };
        return text(message)
            .test_id("chat-context-status")
            .selectable(true)
            .text_size(px(12.0))
            .text_color(palette::text_subdued())
            .into_element();
    };

    let table = context_table(&usage);

    let deferred: Vec<String> = usage
        .categories
        .iter()
        .filter(|c| c.kind == ChatContextKind::Deferred && c.tokens > 0)
        .map(|c| format!("{} · {}", c.name, compact_tokens(c.tokens)))
        .collect();

    let mut body = view()
        .gap(px(14.0))
        .child(context_summary(&usage, context.running))
        .child(table);
    if !deferred.is_empty() {
        body = body.child(
            text(format!(
                "Not in the window until the agent asks for them: {}.",
                deferred.join(", ")
            ))
            .text_size(px(11.5))
            .text_color(palette::text_subdued()),
        );
    }
    for group in &usage.groups {
        body = body.child(context_group(group));
    }
    let mut notes = Vec::new();
    if !usage.has_breakdown {
        notes.push(format!(
            "{} reports how full the window is, not what fills it.",
            store::agent_label(&context.provider)
        ));
    }
    if let Some(at) = usage.autocompact_at {
        notes.push(format!(
            "The conversation is compacted automatically at {} tokens.",
            compact_tokens(at)
        ));
    }
    let ago = match relative_time(usage.captured_at).as_str() {
        "now" => "just now".to_owned(),
        ago => format!("{ago} ago"),
    };
    notes.push(format!("Last reported by the agent {ago}."));
    body.child(
        text(notes.join(" "))
            .text_size(px(11.5))
            .text_color(palette::text_subdued()),
    )
    .into_element()
}

fn context_summary(usage: &ChatContextUsage, running: bool) -> impl IntoElement {
    let fraction = if usage.window_tokens == 0 {
        0.0
    } else {
        (usage.used_tokens as f32 / usage.window_tokens as f32).clamp(0.0, 1.0)
    };
    let mut detail = Vec::new();
    if usage.window_tokens > 0 {
        detail.push(format!("{}% full", usage.used_percent()));
    }
    if let Some(model) = usage.model.as_ref() {
        detail.push(model.clone());
    }
    if running {
        detail.push("live".to_owned());
    }
    view()
        .gap(px(3.0))
        .child(
            text(context_total_label(usage.used_tokens, usage.window_tokens))
                .test_id("chat-context-total")
                .tabular_nums()
                .text_size(px(17.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(when(
            {
                let shown = !detail.is_empty();
                move || shown
            },
            {
                let detail = detail.join(" · ");
                move || {
                    text(detail.clone())
                        .text_size(px(11.5))
                        .text_color(if fraction >= 0.7 {
                            fullness_color(fraction)
                        } else {
                            palette::text_subdued()
                        })
                }
            },
        ))
}

/// "4.2K of 200K tokens", or "4.2K tokens" before the window's size is known.
fn context_total_label(used: u64, window: u64) -> String {
    if window > 0 {
        format!(
            "{} of {} tokens",
            compact_tokens(used),
            compact_tokens(window)
        )
    } else {
        format!("{} tokens", compact_tokens(used))
    }
}

/// Which icon a slice of the window gets.
fn context_slice_of(category: &factory_chat::ChatContextCategory) -> icons::ContextSlice {
    use icons::ContextSlice;
    match category.kind {
        ChatContextKind::Free => return ContextSlice::Free,
        ChatContextKind::Buffer => return ContextSlice::Reserve,
        ChatContextKind::Used | ChatContextKind::Deferred => {}
    }
    let id = category.id.to_ascii_lowercase();
    let name = category.name.to_ascii_lowercase();
    let either = |needle: &str| id.contains(needle) || name.contains(needle);
    if either("mcp") {
        ContextSlice::McpTools
    } else if either("tool") {
        ContextSlice::Tools
    } else if either("prompt") || either("instruction") {
        ContextSlice::Prompt
    } else if either("agent") {
        ContextSlice::Agents
    } else if either("memory") {
        ContextSlice::Memory
    } else if either("skill") {
        ContextSlice::Skills
    } else if either("reply") {
        ContextSlice::Reply
    } else if either("message") || either("conversation") {
        ContextSlice::Messages
    } else {
        ContextSlice::Other
    }
}

/// One row of a [`usage_table`].
struct UsageRow {
    id: String,
    icon: Option<(icons::ContextSlice, AdaptiveColor)>,
    name: String,
    tokens: String,
    share: String,
    /// A total row, set apart from the rows above it.
    total: bool,
}

/// A table of token counts: a column of named, colored-icon rows, their tokens, and their
/// share of a whole. Screen readers get a table with column headers; the icons are hidden
/// from them since each row's name says what it is.
fn usage_table(
    test_id: &str,
    label: &'static str,
    first_column: &'static str,
    tokens_width: f32,
    rows: Vec<UsageRow>,
) -> impl IntoElement {
    const SHARE_COL: f32 = 44.0;
    let header_cell = |label: &'static str| {
        text(label)
            .role(AccessibilityRole::ColumnHeader)
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_subdued())
    };
    let header = view()
        .role(AccessibilityRole::Row)
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(8.0))
        .py(px(5.0))
        .bg(palette::table_header_bg())
        .border_b_1()
        .border_color(palette::divider_color())
        .child(header_cell(first_column).flex_1().min_w(px(0.0)))
        .child(header_cell("Tokens").w(px(tokens_width)).text_right())
        .child(header_cell("Share").w(px(SHARE_COL)).text_right());

    let last = rows.len().saturating_sub(1);
    let mut body = view().role(AccessibilityRole::RowGroup);
    for (index, row) in rows.into_iter().enumerate() {
        let weight = if row.total {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        };
        let mut name_cell = view()
            .role(AccessibilityRole::Cell)
            .flex_1()
            .min_w(px(0.0))
            .flex_row()
            .items_center()
            .gap(px(7.0));
        if let Some((slice, color)) = row.icon {
            name_cell = name_cell.child(
                view()
                    .accessibility_elements_hidden(true)
                    .child(icons::context_slice(slice, color)),
            );
        }
        name_cell = name_cell.child(
            text(row.name)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .font_weight(if row.total {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if row.total {
                    palette::text_primary()
                } else {
                    palette::text_secondary()
                }),
        );
        let mut line = view()
            .test_id(&format!("{test_id}-row-{}", row.id))
            .role(AccessibilityRole::Row)
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(8.0))
            .py(px(6.0))
            .child(name_cell)
            .child(
                text(row.tokens)
                    .role(AccessibilityRole::Cell)
                    .w(px(tokens_width))
                    .text_right()
                    .tabular_nums()
                    .text_size(px(12.0))
                    .font_weight(weight)
                    .text_color(palette::text_primary()),
            )
            .child(
                text(row.share)
                    .role(AccessibilityRole::Cell)
                    .w(px(SHARE_COL))
                    .text_right()
                    .tabular_nums()
                    .text_size(px(11.5))
                    .text_color(palette::text_subdued()),
            );
        if row.total {
            line = line.bg(palette::table_header_bg());
        }
        if index != last {
            line = line.border_b_1().border_color(palette::divider_color());
        }
        body = body.child(line);
    }

    view()
        .test_id(test_id)
        .role(AccessibilityRole::Table)
        .label(label)
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::border_color())
        .overflow_hidden()
        .bg(palette::card_bg())
        .child(header)
        .child(body)
}

/// The window's slices as a table: what is in it, the compaction reserve, then free space;
/// each with a colored icon, its tokens, and its share of the window.
fn context_table(usage: &ChatContextUsage) -> impl IntoElement {
    let window = usage.window_tokens;
    let rows = [
        ChatContextKind::Used,
        ChatContextKind::Buffer,
        ChatContextKind::Free,
    ]
    .into_iter()
    .flat_map(|kind| usage.categories.iter().filter(move |c| c.kind == kind))
    .map(|category| {
        let slice = context_slice_of(category);
        UsageRow {
            id: category.id.clone(),
            icon: Some((slice, palette::context_slice_color(slice))),
            name: category.name.clone(),
            tokens: compact_tokens(category.tokens),
            share: if window > 0 {
                window_share(category.tokens, window)
            } else {
                "—".to_owned()
            },
            total: false,
        }
    })
    .collect();
    usage_table(
        "chat-context-table",
        "Context window breakdown",
        "Portion",
        52.0,
        rows,
    )
}

// --- Token use ---------------------------------------------------------------------------

/// "17,631".
fn grouped_tokens(tokens: u64) -> String {
    let digits = tokens.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// The chat's tokens by kind (input, output, cache reads and writes), live while a reply runs.
fn token_use_section(context: &ActiveChatContext) -> AnyElement {
    let tokens = context.tokens;
    let total = tokens.total();
    if total == 0 && context.recorded_tokens == 0 {
        return view().into_element();
    }
    use icons::ContextSlice;
    let mut kinds = vec![
        ("input", "Input", ContextSlice::Input, tokens.input),
        ("output", "Output", ContextSlice::Output, tokens.output),
        (
            "cache_read",
            "Cache reads",
            ContextSlice::CacheRead,
            tokens.cache_read,
        ),
    ];
    // Only Claude reports writing to the prompt cache.
    if context.provider == "claude" || tokens.cache_write > 0 {
        kinds.push((
            "cache_write",
            "Cache writes",
            ContextSlice::CacheWrite,
            tokens.cache_write,
        ));
    }
    let mut rows: Vec<UsageRow> = kinds
        .into_iter()
        .map(|(id, name, slice, count)| UsageRow {
            id: id.to_owned(),
            icon: Some((slice, palette::context_slice_color(slice))),
            name: name.to_owned(),
            tokens: grouped_tokens(count),
            share: if total > 0 {
                window_share(count, total)
            } else {
                "—".to_owned()
            },
            total: false,
        })
        .collect();
    rows.push(UsageRow {
        id: "total".to_owned(),
        icon: None,
        name: "Total".to_owned(),
        tokens: grouped_tokens(total),
        share: if total > 0 {
            "100%".to_owned()
        } else {
            "—".to_owned()
        },
        total: true,
    });

    let mut notes = vec![
        "Cache reads are prompt input served from the provider's cache, billed far below fresh input."
            .to_owned(),
    ];
    if context.running {
        notes.push(
            "Counts update with each model request; the provider's totals settle them when the reply ends."
                .to_owned(),
        );
    } else if context.recorded_tokens > total {
        notes.push(format!(
            "{} tokens from earlier replies weren't recorded by kind.",
            grouped_tokens(context.recorded_tokens - total)
        ));
    }

    view()
        .gap(px(8.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    text("Tokens used in this chat")
                        .role(AccessibilityRole::Header)
                        .flex_1()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(when(
                    {
                        let running = context.running;
                        move || running
                    },
                    || {
                        text("Live")
                            .test_id("chat-tokens-live")
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded_full()
                            .bg(palette::status_running_bg())
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::link_blue())
                    },
                )),
        )
        .child(usage_table(
            "chat-tokens-table",
            "Tokens used in this chat",
            "Kind",
            66.0,
            rows,
        ))
        .child(
            text(notes.join(" "))
                .text_size(px(11.5))
                .text_color(palette::text_subdued()),
        )
        .into_element()
}

fn context_group(group: &factory_chat::ChatContextGroup) -> impl IntoElement {
    let mut list = view().gap(px(4.0));
    for item in group.items.iter().take(CONTEXT_GROUP_SHOWN) {
        list = list.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(item.name.clone())
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(palette::text_secondary()),
                )
                .child(
                    text(compact_tokens(item.tokens))
                        .tabular_nums()
                        .text_size(px(11.5))
                        .text_color(palette::text_subdued()),
                ),
        );
    }
    let hidden = group
        .total_items
        .max(group.items.len())
        .saturating_sub(CONTEXT_GROUP_SHOWN);
    if hidden > 0 {
        list = list.child(
            text(format!("+{hidden} more"))
                .text_size(px(11.5))
                .text_color(palette::text_subdued()),
        );
    }
    view()
        .gap(px(6.0))
        .child(
            text(format!(
                "{} · {}",
                group.title,
                group.total_items.max(group.items.len())
            ))
            .text_size(px(11.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_secondary()),
        )
        .child(list)
}

/// "Implementer · Claude · 3 messages · 12.4K tokens · $0.08", with `~$0.08` for a cost the
/// agent worked out at API rates itself.
fn chat_meta_line(meta: &ActiveChatMeta) -> String {
    let mut parts = Vec::new();
    let provider = store::agent_label(&meta.provider);
    if meta.agent_label != provider {
        parts.push(meta.agent_label.clone());
    }
    parts.push(provider);
    if let Some(model) = meta.model.as_ref() {
        parts.push(model.clone());
    }
    if let Some(effort) = meta.reasoning_effort.as_ref() {
        parts.push(format!(
            "{} effort",
            store::effort_label(&meta.provider, effort)
        ));
    }
    parts.push(match meta.message_count {
        1 => "1 message".to_owned(),
        n => format!("{n} messages"),
    });
    if meta.total_tokens > 0 {
        parts.push(format!("{} tokens", format_tokens(meta.total_tokens)));
    }
    parts.extend(chat_cost_text(
        meta.total_cost_cents,
        meta.cost_is_estimate,
        meta.cost_unreported,
    ));
    parts.join(" · ")
}

/// What a chat's meta line says of its cost: what its agents reported (`$0.08`), saying so when
/// some replies reported no cost for their tokens, which Bruk can't price itself. Nothing for a
/// chat that hasn't cost anything yet.
fn chat_cost_text(cents: u64, cost_is_estimate: bool, cost_unreported: bool) -> Option<String> {
    match (cents, cost_unreported) {
        (0, false) => None,
        (0, true) => Some("no cost reported".to_owned()),
        (_, false) => Some(format_cost_cents(cents, cost_is_estimate)),
        (_, true) => Some(format!(
            "{} for the replies that reported a cost",
            format_cost_cents(cents, cost_is_estimate)
        )),
    }
}

fn chat_entry_view(row: ReadSignal<ChatEntryRow>) -> AnyElement {
    // A position's kind of entry never changes (transcripts only grow), so the row's shape is
    // fixed and only its content follows the signal.
    let first = row.get_untracked();
    match first.entry {
        ChatEntry::User { .. } => user_message(row).into_element(),
        ChatEntry::Assistant { .. } => assistant_message(row, first.provider).into_element(),
        ChatEntry::Tool { .. } => tool_call_row(row).into_element(),
        ChatEntry::Reasoning { .. } => reasoning_row(row).into_element(),
        ChatEntry::Notice { .. } => notice_row(row).into_element(),
        ChatEntry::McpProblem { problem, .. } => {
            let (chat_id, index) = (first.chat_id.clone(), first.index);
            view()
                .ml(px(34.0))
                .child(dynamic(move || {
                    let actions = store::chat_mcp_offer(&chat_id, index)
                        .map(|offer| mcp_offer_actions(&offer, &chat_id, index))
                        .unwrap_or_default();
                    factory_ui_common::mcp::mcp_problem_banner_with(problem.clone(), None, actions)
                }))
                .into_element()
        }
        ChatEntry::SecretProblem { problem } => view()
            .ml(px(34.0))
            .child(factory_ui_common::secrets::secret_problem_banner(
                problem, None,
            ))
            .into_element(),
        ChatEntry::Subagent { .. } => subagent_row(row).into_element(),
        ChatEntry::SubagentWait { .. } => subagent_wait_row(row).into_element(),
    }
}

/// The colour that says how a subagent's run stands.
fn subagent_status_color(status: SubagentStatus) -> AdaptiveColor {
    match status {
        SubagentStatus::Queued | SubagentStatus::Stopped => palette::text_secondary(),
        SubagentStatus::Running => palette::link_blue(),
        SubagentStatus::Finished => palette::success_text(),
        SubagentStatus::Failed => palette::destructive_text(),
    }
}

fn subagent_status_icon(status: SubagentStatus) -> AnyElement {
    let color = subagent_status_color(status);
    match status {
        SubagentStatus::Queued => icons::status_queued(color).into_element(),
        SubagentStatus::Running => icons::status_running(color).into_element(),
        SubagentStatus::Finished => icons::check(color).into_element(),
        SubagentStatus::Failed => icons::close_x(color).into_element(),
        SubagentStatus::Stopped => icons::stop_square(color).into_element(),
    }
}

/// A subagent the agent started (BRUK-113), where its start call was: a folded line naming it,
/// saying how it stands and what it took, that opens to its task, what it did (its replies,
/// reasoning, tool calls and notices) and its report. A line too long for the transcript cuts its
/// name and its status with an ellipsis, so it stays inside (BRUK-239).
fn subagent_row(row: ReadSignal<ChatEntryRow>) -> impl IntoElement {
    let open = signal(false);
    let first = row.get_untracked();
    let index = first.index;
    let (label, child_id) = match &first.entry {
        ChatEntry::Subagent { run } => (format!("Subagent {}", run.label()), run.child_id.clone()),
        _ => (String::new(), String::new()),
    };
    let run = move || match row.get().entry {
        ChatEntry::Subagent { run } => run,
        _ => ChatSubagentRun::default(),
    };

    let summary = step_summary()
        .child(dynamic(move || subagent_status_icon(run().status)))
        .child(
            text("Subagent")
                .flex_shrink_0()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
        .child(
            text(move || run().label())
                .shrink_and_truncate()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
        .child(
            text(move || first_line(&run().task))
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
        .child(
            view()
                .test_id(&format!("chat-subagent-status-{child_id}"))
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .child(
                    text(move || run().status_line())
                        .shrink_and_truncate()
                        .tabular_nums()
                        .text_size(px(11.5))
                        .text_color(move || subagent_status_color(run().status)),
                ),
        );

    view()
        .pl(px(34.0))
        .min_w(px(0.0))
        .gap(px(6.0))
        .child(step_header(
            &format!("chat-subagent-{index}"),
            label,
            open,
            summary,
        ))
        .child(when(
            move || open.get(),
            move || {
                view()
                    .test_id(&format!("chat-subagent-{index}-details"))
                    .ml(px(22.0))
                    .min_w(px(0.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette::divider_color())
                    .bg(palette::card_inset_bg())
                    .overflow_hidden()
                    .child(step_section(
                        &format!("chat-subagent-{index}-task-block"),
                        || "Task",
                        move || run().task,
                        false,
                    ))
                    .child(dynamic(move || {
                        subagent_activity(index, &run()).into_element()
                    }))
                    .child(when(
                        move || run().status.is_over(),
                        move || {
                            view()
                                .test_id(&format!("chat-subagent-{index}-report"))
                                .child(step_section(
                                    &format!("chat-subagent-{index}-report-block"),
                                    || "Report",
                                    move || run().report,
                                    true,
                                ))
                        },
                    ))
            },
        ))
}

/// What a subagent did, in order: its replies, its reasoning's first line, its tool calls and how
/// each ended, and its notices.
fn subagent_activity(index: usize, run: &ChatSubagentRun) -> impl IntoElement {
    let mut list = view()
        .test_id(&format!("chat-subagent-{index}-activity"))
        .min_w(px(0.0))
        .gap(px(6.0))
        .px(px(11.0))
        .py(px(8.0))
        .border_t_1()
        .border_color(palette::divider_color());
    if run.entries.is_empty() {
        let waiting = match run.status {
            SubagentStatus::Queued => "Waiting for another subagent to finish\u{2026}",
            SubagentStatus::Running => "Working\u{2026}",
            _ => "It did nothing it could show.",
        };
        return list.child(
            text(waiting)
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    }
    for entry in &run.entries {
        list = list.child(match entry {
            ChatEntry::Assistant { text: said, .. } => text(said.clone())
                .selectable(true)
                .text_size(px(12.5))
                .text_color(palette::text_primary())
                .into_element(),
            ChatEntry::Reasoning { text: thought } => {
                text(format!("Thinking: {}", first_line(thought)))
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(palette::text_muted())
                    .into_element()
            }
            ChatEntry::Tool {
                verb,
                target,
                status,
                detail,
                ..
            } => {
                let mut line = view()
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .min_w(px(0.0))
                    .child(match status {
                        ChatToolStatus::Running => {
                            icons::status_running(palette::link_blue()).into_element()
                        }
                        ChatToolStatus::Succeeded => {
                            icons::check(palette::success_text()).into_element()
                        }
                        ChatToolStatus::Failed => {
                            icons::close_x(palette::destructive_text()).into_element()
                        }
                    })
                    .child(
                        text(verb.clone())
                            .flex_shrink_0()
                            .text_size(px(12.0))
                            .text_color(palette::text_secondary()),
                    )
                    .child(
                        text(target.clone())
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .app_class("font-mono")
                            .text_size(px(11.5))
                            .text_color(palette::text_muted()),
                    );
                // Shrinks below its cap in a narrow transcript (BRUK-239).
                if *status == ChatToolStatus::Failed && !detail.is_empty() {
                    line = line.child(
                        text(detail.clone())
                            .shrink_and_truncate()
                            .max_w(px(220.0))
                            .text_size(px(11.0))
                            .text_color(palette::destructive_text()),
                    );
                }
                line.into_element()
            }
            ChatEntry::Notice {
                text: said, tone, ..
            } => text(said.clone())
                .text_size(px(12.0))
                .text_color(if *tone == ChatNoticeTone::Error {
                    palette::destructive_text()
                } else {
                    palette::warning_text()
                })
                .into_element(),
            // A subagent has no subagents, messages from the user or banners of its own.
            _ => view().into_element(),
        });
    }
    list
}

/// A wait of the agent for its subagents (BRUK-113): the reports it got and the subagents still
/// to come.
fn subagent_wait_row(row: ReadSignal<ChatEntryRow>) -> impl IntoElement {
    let index = row.get_untracked().index;
    let wait = move || match row.get().entry {
        ChatEntry::SubagentWait { wait } => wait,
        _ => SubagentWait::default(),
    };
    view()
        .test_id(&format!("chat-subagent-wait-{index}"))
        .pl(px(34.0))
        .min_w(px(0.0))
        .gap(px(3.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .min_w(px(0.0))
                .child(icons::clock_progress(13.0, palette::text_muted()))
                .child(
                    text("Waited for subagents")
                        .flex_shrink_0()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                )
                .child(
                    text(move || wait().headline())
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(dynamic(move || {
            let mut lines = view().pl(px(21.0)).gap(px(1.0));
            for line in wait().lines() {
                lines = lines.child(
                    text(line)
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                );
            }
            lines.into_element()
        }))
}

/// Start Without It for a server that stopped the chat's latest turn (it sends the message again),
/// and Start Without All of Them when other servers stopped it too; Leave It Out for one the reply
/// went on without.
fn mcp_offer_actions(
    offer: &store::ChatMcpOffer,
    chat_id: &str,
    index: usize,
) -> Vec<factory_ui_common::mcp::McpBannerAction> {
    let (label, test_id) = if offer.retry {
        ("Start Without It", "chat-mcp-start-without")
    } else {
        ("Leave It Out", "chat-mcp-leave-out")
    };
    let one = chat_id.to_owned();
    let mut actions = vec![factory_ui_common::mcp::McpBannerAction {
        label,
        test_id,
        on_press: std::rc::Rc::new(move || store::start_chat_without_mcp_server(&one, index)),
    }];
    if offer.retry && !offer.others.is_empty() {
        let all = chat_id.to_owned();
        actions.push(factory_ui_common::mcp::McpBannerAction {
            label: "Start Without All of Them",
            test_id: "chat-mcp-start-without-all",
            on_press: std::rc::Rc::new(move || store::start_chat_without_mcp_servers(&all, index)),
        });
    }
    actions
}

fn user_message(row: ReadSignal<ChatEntryRow>) -> impl IntoElement {
    let text_of = move || match row.get().entry {
        ChatEntry::User { text, .. } => text,
        _ => String::new(),
    };
    let attachments = move || match row.get().entry {
        ChatEntry::User { attachments, .. } => attachments,
        _ => Vec::new(),
    };

    view()
        .items_end()
        .gap(px(6.0))
        .pl(px(64.0))
        .child(dynamic(move || {
            let attachments = attachments();
            if attachments.is_empty() {
                return view().into_element();
            }
            let mut list = view().flex_row().flex_wrap().justify_end().gap(px(6.0));
            for attachment in attachments {
                list = list.child(sent_attachment(attachment));
            }
            list.into_element()
        }))
        .child(when(
            move || !text_of().is_empty(),
            move || {
                // Capped at the row's width so a long message wraps instead of running off
                // the leading edge.
                view()
                    .max_w(relative(1.0))
                    .min_w(px(0.0))
                    .px(px(13.0))
                    .py(px(9.0))
                    .rounded(px(12.0))
                    .bg(palette::subtle_surface_bg())
                    .border_1()
                    .border_color(palette::divider_color())
                    .child(
                        text(text_of)
                            .selectable(true)
                            .text_size(px(13.0))
                            .text_color(palette::text_primary()),
                    )
            },
        ))
}

/// A file sent with a message: a thumbnail for images, a chip for other files. Pressing it
/// opens the chat's copy in its default app.
fn sent_attachment(attachment: ChatAttachment) -> impl IntoElement {
    let path = attachment.path.clone();
    let open = move || {
        let opened = path.clone();
        let answer = nsh_core::element::open_path(opened.clone());
        spawn(async move {
            if answer.await.is_err() {
                store::set_status_message(format!("Couldn't open '{}'.", opened.display()));
            }
        });
    };
    let label = format!("Open {}", attachment.name);
    if attachment.is_image() {
        return button()
            .test_id("chat-sent-attachment")
            .accessibility_label(label)
            .on_press(open)
            .rounded(px(10.0))
            .overflow_hidden()
            .border_1()
            .border_color(palette::divider_color())
            .active(|s| s.opacity(0.85))
            .child(
                image(attachment.path.to_string_lossy().into_owned())
                    .w(px(180.0))
                    .h(px(120.0))
                    .bg(palette::subtle_surface_bg()),
            )
            .into_element();
    }
    button()
        .test_id("chat-sent-attachment")
        .accessibility_label(label)
        .on_press(open)
        .child(file_chip(
            attachment.name,
            attachment.mime_type,
            attachment.size_bytes,
        ))
        .active(|s| s.opacity(0.85))
        .into_element()
}

/// A file's icon, name and size.
fn file_chip(name: String, mime_type: String, size_bytes: u64) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .max_w(px(260.0))
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::divider_color())
        .bg(palette::card_bg())
        .child(icons::file_doc(palette::text_muted()))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(1.0))
                .child(
                    text(name)
                        .truncate()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(format!(
                        "{} · {}",
                        file_kind(&mime_type),
                        format_bytes(size_bytes)
                    ))
                    .truncate()
                    .text_size(px(10.5))
                    .text_color(palette::text_muted()),
                ),
        )
}

/// "PDF", "PNG", "Text", "File".
fn file_kind(mime_type: &str) -> String {
    match mime_type {
        "application/pdf" => "PDF".to_owned(),
        "application/octet-stream" | "" => "File".to_owned(),
        "text/plain" => "Text".to_owned(),
        other => other
            .rsplit('/')
            .next()
            .map(|sub| {
                sub.trim_start_matches("x-")
                    .split('+')
                    .next()
                    .unwrap_or(sub)
            })
            .map(str::to_uppercase)
            .unwrap_or_else(|| "File".to_owned()),
    }
}

fn assistant_message(row: ReadSignal<ChatEntryRow>, provider: AgentProviderId) -> impl IntoElement {
    view()
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .child(provider_badge(provider))
        .child(
            view().flex_1().min_w(px(0.0)).pt(px(2.0)).child(
                text_view()
                    .markdown(move || match row.get().entry {
                        ChatEntry::Assistant { text, .. } => Some(SharedString::from(text)),
                        _ => None,
                    })
                    .options(move || MarkdownOptions {
                        // Replies talk about shell and code: `$VAR` is not a formula, and raw
                        // HTML is shown as text.
                        math: false,
                        html: false,
                        streaming: matches!(
                            row.get().entry,
                            ChatEntry::Assistant {
                                streaming: true,
                                ..
                            }
                        ),
                        ..MarkdownOptions::default()
                    })
                    .selectable(true)
                    .links(TextViewLinks::Open),
            ),
        )
}

fn provider_badge(provider: AgentProviderId) -> impl IntoElement {
    view()
        .w(px(24.0))
        .h(px(24.0))
        .flex_shrink_0()
        .rounded(px(6.0))
        .bg(palette::subtle_surface_bg())
        .border_1()
        .border_color(palette::divider_color())
        .items_center()
        .justify_center()
        .child(
            text(move || store::agent_badge(&provider))
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_secondary()),
        )
}

/// One tool call: a folded line (status, tool, what it works on) that opens to everything the
/// agent passed the tool and everything it gave back, so the step can be audited in full.
fn tool_call_row(row: ReadSignal<ChatEntryRow>) -> impl IntoElement {
    let open = signal(false);
    let first = row.get_untracked();
    let index = first.index;
    let label = match &first.entry {
        ChatEntry::Tool { verb, target, .. } => format!("{verb} {target}").trim().to_owned(),
        _ => String::new(),
    };
    let tool = move || match row.get().entry {
        ChatEntry::Tool {
            verb,
            target,
            status,
            detail,
            input,
            output,
            ..
        } => ToolView {
            verb,
            target,
            status,
            detail,
            input,
            output,
        },
        _ => ToolView::default(),
    };

    let summary = step_summary()
        .child(dynamic(move || match tool().status {
            ChatToolStatus::Running => icons::status_running(palette::link_blue()).into_element(),
            ChatToolStatus::Succeeded => icons::check(palette::success_text()).into_element(),
            ChatToolStatus::Failed => icons::close_x(palette::destructive_text()).into_element(),
        }))
        .child(
            text(move || tool().verb)
                .flex_shrink_0()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
        .child(
            text(move || tool().target)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .app_class("font-mono")
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
        .child(when(
            move || {
                let tool = tool();
                tool.status == ChatToolStatus::Failed && !tool.detail.is_empty()
            },
            // Shrinks below its cap in a narrow transcript (BRUK-239).
            move || {
                text(move || tool().detail)
                    .shrink_and_truncate()
                    .max_w(px(260.0))
                    .text_size(px(11.0))
                    .text_color(palette::destructive_text())
            },
        ));

    view()
        .pl(px(34.0))
        .min_w(px(0.0))
        .gap(px(6.0))
        .child(step_header(
            &format!("chat-tool-{index}"),
            label,
            open,
            summary,
        ))
        .child(when(
            move || open.get(),
            move || {
                view()
                    .test_id(&format!("chat-tool-{index}-details"))
                    .ml(px(22.0))
                    .min_w(px(0.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette::divider_color())
                    .bg(palette::card_inset_bg())
                    .overflow_hidden()
                    .child(step_section(
                        &format!("chat-tool-{index}-input-block"),
                        move || {
                            if is_command_tool(&tool().verb) {
                                "Command"
                            } else {
                                "Input"
                            }
                        },
                        move || {
                            let tool = tool();
                            if !tool.input.is_empty() {
                                tool.input
                            } else if !tool.target.is_empty() {
                                // Older chats kept only this one-line summary.
                                tool.target
                            } else {
                                "(none)".to_owned()
                            }
                        },
                        false,
                    ))
                    .child(step_section(
                        &format!("chat-tool-{index}-output-block"),
                        || "Output",
                        move || {
                            let tool = tool();
                            if !tool.output.is_empty() {
                                tool.output
                            } else if tool.status == ChatToolStatus::Running {
                                "Running…".to_owned()
                            } else if !tool.detail.is_empty() {
                                tool.detail
                            } else {
                                "(no output)".to_owned()
                            }
                        },
                        true,
                    ))
            },
        ))
}

/// What a tool call row shows.
#[derive(Clone, Default, PartialEq)]
struct ToolView {
    verb: String,
    target: String,
    status: ChatToolStatus,
    detail: String,
    input: String,
    output: String,
}

/// Tools whose input is a command line.
fn is_command_tool(verb: &str) -> bool {
    matches!(verb, "Bash" | "Shell" | "BashOutput" | "PowerShell")
}

/// The agent's reasoning: folded under "Thinking", opening to the whole text.
fn reasoning_row(row: ReadSignal<ChatEntryRow>) -> impl IntoElement {
    let open = signal(false);
    let index = row.get_untracked().index;
    let text_of = move || match row.get().entry {
        ChatEntry::Reasoning { text } => text,
        _ => String::new(),
    };
    let summary = step_summary()
        .child(icons::question_bubble(palette::text_muted()))
        .child(
            text("Thinking")
                .flex_shrink_0()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
        .child(
            text(move || first_line(&text_of()))
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );

    view()
        .pl(px(34.0))
        .min_w(px(0.0))
        .gap(px(6.0))
        .child(step_header(
            &format!("chat-reasoning-{index}"),
            "Thinking".to_owned(),
            open,
            summary,
        ))
        .child(when(
            move || open.get(),
            move || {
                view()
                    .test_id(&format!("chat-reasoning-{index}-details"))
                    .ml(px(22.0))
                    .min_w(px(0.0))
                    .px(px(11.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette::divider_color())
                    .bg(palette::card_inset_bg())
                    .child(
                        text(text_of)
                            .w_full()
                            .min_w(px(0.0))
                            .selectable(true)
                            .text_size(px(12.0))
                            .text_color(palette::text_secondary()),
                    )
            },
        ))
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// The row a folded step's summary is laid out in.
fn step_summary() -> View {
    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(8.0))
}

/// The pressable line of a folded transcript step: a disclosure chevron, then its summary.
/// Pressing it opens or closes the step's details.
fn step_header(
    test_id: &str,
    label: String,
    open: Signal<bool>,
    summary: impl IntoElement + 'static,
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .accessibility_label(label)
        .on_press(move || open.update(|open| *open = !*open))
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .min_w(px(0.0))
        .py(px(2.0))
        .rounded(px(5.0))
        .hover(|s| s.opacity(0.8))
        .child(dynamic(move || {
            if open.get() {
                icons::chevron_down(palette::text_muted()).into_element()
            } else {
                icons::chevron_right(palette::text_muted()).into_element()
            }
        }))
        .child(summary)
}

/// A labelled block of a step's details, monospaced and selectable so it can be copied, under
/// the test id `test_id`.
///
/// Its text wraps at the block's width, but a line with a run too long to wrap (a lockfile hash, a
/// base64 string, a long URL) can't, and the details' `overflow_hidden` would cut its end off
/// (BRUK-239). So the text is in a wrapping monospace block, a text for each of its paragraphs: a
/// paragraph with such a run is as wide as the run, and the block scrolls sideways to it, while
/// the others still wrap at the block's width. The paragraphs select together, and a copy gives the
/// text as it is.
fn step_section(
    test_id: &str,
    title: impl Fn() -> &'static str + 'static,
    body: impl Fn() -> String + 'static,
    divided: bool,
) -> impl IntoElement {
    let section = view().min_w(px(0.0)).gap(px(4.0)).px(px(11.0)).py(px(8.0));
    let section = if divided {
        section.border_t_1().border_color(palette::divider_color())
    } else {
        section
    };
    let test_id = test_id.to_owned();
    section
        .child(
            text(title)
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_muted()),
        )
        .child(view().selectable(true).child(dynamic(move || {
            let body = body();
            wrapping_mono_block(
                0.0,
                paragraphs(&body).into_iter().map(|paragraph| {
                    text(paragraph.to_owned())
                        .text_size(px(11.5))
                        .text_color(palette::text_primary())
                }),
            )
            .test_id(&test_id)
        })))
}

/// A notice; the error of a turn whose agent didn't open the session in time has Try Again,
/// which sends the message again.
fn notice_row(row: ReadSignal<ChatEntryRow>) -> impl IntoElement {
    let notice = move || match row.get().entry {
        ChatEntry::Notice { text, tone, .. } => (text, tone),
        _ => (String::new(), ChatNoticeTone::Info),
    };
    let try_again = move || {
        let row = row.get();
        store::chat_try_again_offer(&row.chat_id, row.index).then_some((row.chat_id, row.index))
    };
    let is_error = move || notice().1 == ChatNoticeTone::Error;

    view()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .ml(px(34.0))
        .px(px(11.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(move || {
            if is_error() {
                palette::pill_error_border()
            } else {
                palette::divider_color()
            }
        })
        .bg(move || {
            if is_error() {
                palette::pill_error_bg()
            } else {
                palette::subtle_surface_bg()
            }
        })
        .child(dynamic(move || {
            if is_error() {
                icons::alert_circle(palette::pill_error_text()).into_element()
            } else {
                icons::info_circle(palette::text_muted()).into_element()
            }
        }))
        .child(
            text(move || notice().0)
                .flex_1()
                .min_w(px(0.0))
                .selectable(true)
                .text_size(px(12.0))
                .text_color(move || {
                    if is_error() {
                        palette::pill_error_text()
                    } else {
                        palette::text_secondary()
                    }
                }),
        )
        .child(dynamic(move || {
            let Some((chat_id, index)) = try_again() else {
                return view().into_element();
            };
            button()
                .test_id("chat-try-again")
                .accessibility_label("Try Again")
                .on_press(move || store::try_chat_turn_again(&chat_id, index))
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(
                    text("Try Again")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                )
                .into_element()
        }))
}

/// What a question the running turn waits on shows.
#[derive(Clone, Debug, PartialEq)]
struct PromptShown {
    chat_id: String,
    id: String,
    question: String,
    /// The command to run, or the host to reach.
    target: String,
    is_network: bool,
    warning: Option<String>,
    /// How long it waits for an answer.
    wait: String,
}

/// A question the running turn waits on (a host to reach, a command to run outside the sandbox),
/// with Allow Once and Deny. Nothing here allows it for longer. What it says changes in place, so
/// its buttons stay as the chat changes around it.
fn permission_prompt_card(prompt: ReadSignal<PromptShown>) -> impl IntoElement {
    let (chat_id, prompt_id) = prompt.with_untracked(|p| (p.chat_id.clone(), p.id.clone()));
    let is_network = computed(move || prompt.with(|p| p.is_network));
    let warning = computed(move || prompt.with(|p| p.warning.clone()));
    let card = view()
        .test_id("chat-permission-prompt")
        .ml(px(34.0))
        .p(px(12.0))
        .gap(px(10.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(move || {
            if warning.with(Option::is_some) {
                palette::pill_warning_border()
            } else {
                palette::border_color()
            }
        })
        .bg(palette::card_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .child(dynamic(move || {
                    if is_network.get() {
                        icons::globe(palette::text_muted()).into_element()
                    } else {
                        icons::alert_circle(palette::pill_warning_text()).into_element()
                    }
                }))
                .child(
                    text(move || prompt.with(|p| p.question.clone()))
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            view()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(7.0))
                .bg(palette::subtle_surface_bg())
                .child(
                    text(move || prompt.with(|p| p.target.clone()))
                        .selectable(true)
                        .app_class("font-mono")
                        .text_size(px(12.5))
                        .text_color(palette::text_primary()),
                ),
        )
        .child(when(
            move || warning.with(Option::is_some),
            move || {
                view()
                    .test_id("chat-permission-warning")
                    .flex_row()
                    .items_start()
                    .gap(px(7.0))
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(palette::pill_warning_border())
                    .bg(palette::pill_warning_bg())
                    .child(
                        text(move || warning.get().unwrap_or_default())
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::pill_warning_text()),
                    )
            },
        ));
    let (allow_chat, allow_prompt) = (chat_id.clone(), prompt_id.clone());
    card.child(
        view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                text(move || {
                    prompt.with(|p| format!("Denied if you don't answer within {}.", p.wait))
                })
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
            )
            .child(
                button()
                    .test_id("chat-permission-deny")
                    .accessibility_label("Deny")
                    .on_press(move || store::deny_chat_permission(&chat_id, &prompt_id))
                    .h(px(28.0))
                    .px(px(12.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::control_bg())
                    .items_center()
                    .justify_center()
                    .hover(|s| s.bg(palette::pill_error_bg()))
                    .active(|s| s.opacity(0.82))
                    .child(
                        text("Deny")
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::destructive_text()),
                    ),
            )
            .child(
                button()
                    .test_id("chat-permission-allow-once")
                    .accessibility_label("Allow Once")
                    .on_press(move || store::allow_chat_permission_once(&allow_chat, &allow_prompt))
                    .h(px(28.0))
                    .px(px(12.0))
                    .rounded(px(7.0))
                    .bg(palette::nav_active_bg())
                    .items_center()
                    .justify_center()
                    .active(|s| s.opacity(0.85))
                    .child(
                        text("Allow Once")
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::nav_active_fg()),
                    ),
            ),
    )
}

/// "<agent> is working…" under the transcript while a reply runs. A long agent name in a narrow
/// transcript wraps the line (BRUK-239).
fn working_indicator(meta: Memo<Option<ActiveChatMeta>>) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .pl(px(34.0))
        .child(icons::status_running(palette::link_blue()))
        .child(
            text(move || {
                let name = meta.get().map(|m| m.agent_label).unwrap_or_default();
                if store::active_chat_permission_prompts().is_empty() {
                    format!("{name} is working…")
                } else {
                    format!("{name} is waiting for your answer…")
                }
            })
            .shrink_and_wrap()
            .text_size(px(12.0))
            .text_color(palette::text_muted()),
        )
}

// --- Composer ---------------------------------------------------------------------------

/// The message box with its files and Send, or Stop while a reply runs. What's in the way of sending
/// shows under the box (BRUK-266); `pick_model` opens the new chat's Model picker to fix it.
fn chat_composer(
    draft: Signal<String>,
    pick_model: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let meta = computed(store::active_chat_meta);
    let running = computed(move || meta.get().is_some_and(|m| m.status.is_running()));
    let pending = computed(store::chat_pending_attachments);
    let has_pending = move || pending.with(|p| !p.is_empty());
    let nothing_typed = computed(move || draft.with(|text| text.trim().is_empty()));
    let refusal = computed(move || store::chat_send_refusal(nothing_typed.get()));
    // Why Send would be refused whatever the message says: it's disabled, and says so.
    let blocked = computed(|| store::chat_send_blocked().map(|refusal| refusal.message()));
    // Refused, the message stays, and the notice under the box says why.
    let submit = move || {
        if store::send_chat_message(&draft.get_untracked()) {
            draft.set(String::new());
        }
    };

    view()
        .items_center()
        .px(px(24.0))
        .pt(px(6.0))
        .pb(px(14.0))
        .child(
            view()
                .w_full()
                .max_w(px(TRANSCRIPT_MAX_WIDTH))
                .gap(px(5.0))
                .child(
                    view()
                        // A press outside a field ends its editing, except in a view that takes no
                        // focus: pressing Send, Stop or the paper clip leaves the message box
                        // ready for the next message.
                        .focusable(false)
                        .rounded(px(12.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::card_bg())
                        .child(when(has_pending, move || pending_attachments(pending)))
                        .child(
                    view()
                        .flex_row()
                        .items_end()
                        .gap(px(8.0))
                        .pl(px(7.0))
                        .pr(px(7.0))
                        .py(px(7.0))
                        .child(attach_button())
                        .child(
                            input()
                                .test_id("chat-composer-input")
                                .multiline(true)
                                .submit_behavior(SubmitBehavior::Submit)
                                .auto_focus(true)
                                .value(move || draft.get())
                                .on_change(move |value: &str| draft.set(value.to_owned()))
                                .on_submit(move |_: &str| submit())
                                // Pasted screenshots and files copied in Finder attach; text
                                // still goes in as typed.
                                .on_paste(|paste: &PasteEvent| {
                                    for file in &paste.files {
                                        store::add_pasted_chat_attachment(&file.name, &file.data);
                                    }
                                    if !paste.uris.is_empty() {
                                        store::add_chat_attachment_uris(&paste.uris);
                                    }
                                })
                                .placeholder(move || match meta.get() {
                                    Some(meta) if meta.takes_messages => {
                                        format!("Tell {} more while it works…", meta.agent_label)
                                    }
                                    Some(meta) => format!("Message {}…", meta.agent_label),
                                    None => {
                                        let project = store::selected_project()
                                            .map(|p| p.name)
                                            .unwrap_or_default();
                                        format!("Ask anything about {project}…")
                                    }
                                })
                                .flex_1()
                                .min_w(px(0.0))
                                .max_h(px(180.0))
                                .py(px(5.0))
                                .text_size(px(13.0))
                                .text_color(palette::text_primary()),
                        )
                        .child(dynamic(move || {
                            if running.get() {
                                stop_button().into_element()
                            } else {
                                let send = button()
                                    .test_id("chat-send-btn")
                                    .accessibility_label(move || {
                                        Some(SharedString::from(match blocked.get() {
                                            Some(reason) => format!("Send: {reason}"),
                                            None => "Send".to_owned(),
                                        }))
                                    })
                                    .disabled(move || {
                                        blocked.with(Option::is_some)
                                            || (nothing_typed.get() && !has_pending())
                                    })
                                    .on_press(submit)
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .px(px(12.0))
                                    .py(px(6.5))
                                    .rounded(px(8.0))
                                    .bg(palette::nav_active_bg())
                                    .active(|s| s.opacity(0.85))
                                    .disabled_style(|s| s.opacity(0.45))
                                    .child(icons::arrow_up(palette::nav_active_fg()))
                                    .child(
                                        text("Send")
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette::nav_active_fg()),
                                    );
                                // Around the button: a disabled one takes no pointer.
                                view()
                                    .tooltip(send_blocked_tooltip(blocked))
                                    .child(send)
                                    .into_element()
                            }
                        })),
                        ),
                )
                .child(send_refusal_notice(refusal, meta, pick_model))
                .child(
                    text(move || {
                        let place = match meta.get() {
                            Some(meta) => match meta.worktree {
                                Some(worktree) if meta.workspace == ChatWorkspace::Worktree => {
                                    format!("Works in worktree {}", worktree.branch)
                                }
                                _ if meta.workspace == ChatWorkspace::Worktree => {
                                    "Works in a new worktree".to_owned()
                                }
                                _ => "Works in the project checkout".to_owned(),
                            },
                            None if store::chat_new_workspace() == ChatWorkspace::Worktree => {
                                "Works in a new worktree".to_owned()
                            }
                            None => "Works in the project checkout".to_owned(),
                        };
                        format!(
                            "Return to send · Shift+Return for a new line · Drop or paste files to attach · {place}"
                        )
                    })
                    .test_id("chat-composer-hint")
                    .text_size(px(10.5))
                    .text_color(palette::text_muted()),
                ),
        )
}

/// Why Send is disabled, as the pointer rests on it.
fn send_blocked_tooltip(blocked: Memo<Option<String>>) -> nsh_base::TooltipElement {
    tooltip()
        .disabled(move || blocked.with(Option::is_none))
        .px(px(8.0))
        .py(px(5.0))
        .max_w(px(320.0))
        .rounded(px(6.0))
        .bg(palette::card_bg())
        .border_1()
        .border_color(palette::border_color())
        .child(
            text(move || blocked.get().unwrap_or_default())
                .test_id("chat-send-tooltip")
                .text_size(px(11.5))
                .text_color(palette::text_primary()),
        )
}

/// What's in the way of sending, under the message box, with what fixes it when the app can
/// (BRUK-266): known before Send is pressed, or found by the last press.
fn send_refusal_notice(
    refusal: Memo<Option<store::ChatSendRefusal>>,
    meta: Memo<Option<ActiveChatMeta>>,
    pick_model: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let refused = computed(move || refusal.with(Option::is_some));
    when(
        move || refused.get(),
        move || {
            let message = computed(move || {
                refusal.with(|refusal| refusal.as_ref().map(|r| r.message()).unwrap_or_default())
            });
            let fix = computed(move || refusal.with(|refusal| refusal.as_ref()?.fix()));
            view()
                .test_id("chat-send-refusal")
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .px(px(12.0))
                .py(px(7.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(palette::pill_error_border())
                .bg(palette::pill_error_bg())
                .child(
                    view()
                        .accessible(true)
                        .role(AccessibilityRole::Alert)
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(icons::alert_circle(palette::pill_error_text()))
                        .child(
                            text(move || message.get())
                                .test_id("chat-send-refusal-message")
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(12.0))
                                .text_color(palette::pill_error_text()),
                        ),
                )
                .child(dynamic(move || match fix.get() {
                    Some(fix) => banner_button("chat-send-fix", fix.label(), move || match &fix {
                        store::ChatSendFix::AddAnAgent => store::open_providers_preferences(),
                        store::ChatSendFix::Unlock(action) => take_lock_action(action, meta),
                        store::ChatSendFix::PickModel => pick_model(),
                    })
                    .into_element(),
                    None => view().into_element(),
                }))
        },
    )
}

/// Stops the open chat's running reply.
fn stop_button() -> impl IntoElement {
    button()
        .test_id("chat-stop-btn")
        .accessibility_label("Stop")
        .on_press(store::stop_active_chat)
        .flex_shrink_0()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(6.5))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(icons::stop_square(palette::text_primary()))
        .child(
            text("Stop")
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
}

/// The paper clip: picks files to attach.
fn attach_button() -> impl IntoElement {
    button()
        .test_id("chat-attach-btn")
        .accessibility_label("Attach files")
        .on_press(|| {
            let answer = pick_paths(
                nsh_core::file_dialog::OpenDialog::files()
                    .multiple(true)
                    .title("Attach Files")
                    .button_label("Attach"),
            );
            spawn(async move {
                match answer.await {
                    Ok(Some(paths)) if !paths.is_empty() => store::add_chat_attachments(paths),
                    Ok(_) => {}
                    Err(err) => store::set_status_message(format!("Couldn't choose files: {err}")),
                }
            });
        })
        .w(px(30.0))
        .h(px(30.0))
        .rounded(px(8.0))
        .items_center()
        .justify_center()
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .child(icons::paperclip(palette::text_secondary()))
}

/// The files waiting to go with the next message, each removable.
fn pending_attachments(pending: Memo<Vec<PendingChatAttachment>>) -> impl IntoElement {
    view()
        .test_id("chat-pending-attachments")
        .flex_row()
        .flex_wrap()
        .gap(px(8.0))
        .px(px(10.0))
        .pt(px(10.0))
        .child(each(
            move || pending.get(),
            |attachment: &PendingChatAttachment| attachment.path.clone(),
            |attachment, _| pending_attachment(attachment.get_untracked()),
        ))
}

fn pending_attachment(attachment: PendingChatAttachment) -> impl IntoElement {
    let path = attachment.path.clone();
    let body = if attachment.is_image() {
        view()
            .rounded(px(9.0))
            .overflow_hidden()
            .border_1()
            .border_color(palette::divider_color())
            .child(
                image(attachment.path.to_string_lossy().into_owned())
                    .w(px(64.0))
                    .h(px(64.0))
                    .bg(palette::subtle_surface_bg()),
            )
            .into_element()
    } else {
        file_chip(
            attachment.name.clone(),
            attachment.mime_type.clone(),
            attachment.size_bytes,
        )
        .into_element()
    };

    view()
        .test_id("chat-pending-attachment")
        .pt(px(5.0))
        .pr(px(5.0))
        .child(body)
        .child(
            button()
                .test_id("chat-attachment-remove")
                .accessibility_label(format!("Remove {}", attachment.name))
                .on_press(move || store::remove_chat_attachment(&path))
                .absolute()
                .top(px(0.0))
                .right(px(0.0))
                .w(px(18.0))
                .h(px(18.0))
                .rounded_full()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(icons::close_x(palette::text_secondary())),
        )
}

// --- Changes & Git Drawer ---------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChatDiffScope {
    Uncommitted,
    Branch,
}

/// Opens the Changes drawer; shows file count and +/- stats once inspected.
fn changes_button(meta: Memo<Option<ActiveChatMeta>>) -> impl IntoElement {
    let open = computed(store::chat_changes_open);
    let summary = computed(move || meta.get().and_then(|m| m.git_summary));

    button()
        .test_id("chat-changes-btn")
        .accessibility_label(move || {
            Some(
                match summary.get() {
                    Some(s) if s.uncommitted_files > 0 => format!(
                        "Changes, {} files, +{} -{}",
                        s.uncommitted_files, s.additions, s.deletions
                    ),
                    Some(s) if s.commits_ahead > 0 => {
                        format!("Changes, {} commits ahead", s.commits_ahead)
                    }
                    _ => "Changes".to_owned(),
                }
                .into(),
            )
        })
        .on_press(store::toggle_chat_changes)
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .h(px(28.0))
        .px(px(9.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(move || {
            if open.get() {
                palette::card_selected_border()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if open.get() {
                palette::card_selected_bg()
            } else {
                palette::control_bg()
            }
        })
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(icons::git_diff(palette::text_muted()))
        .child(dynamic(move || match summary.get() {
            Some(s) if s.uncommitted_files > 0 => {
                let noun = if s.uncommitted_files == 1 {
                    "file"
                } else {
                    "files"
                };
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        text(format!("{} {noun}", s.uncommitted_files))
                            .tabular_nums()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_secondary()),
                    )
                    .child(
                        text(format!("+{}", s.additions))
                            .app_class("font-mono")
                            .tabular_nums()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::diff_add_text()),
                    )
                    .child(
                        text(format!("−{}", s.deletions))
                            .app_class("font-mono")
                            .tabular_nums()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::diff_del_text()),
                    )
                    .into_element()
            }
            Some(s) if s.commits_ahead > 0 => {
                let noun = if s.commits_ahead == 1 {
                    "commit"
                } else {
                    "commits"
                };
                text(format!("{} {noun}", s.commits_ahead))
                    .tabular_nums()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::link_blue())
                    .into_element()
            }
            _ => text("Changes")
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary())
                .into_element(),
        }))
}

fn changes_panel() -> impl IntoElement {
    let changes = computed(store::active_chat_changes);
    let scope = signal(ChatDiffScope::Uncommitted);
    let pr_form_open = signal(false);
    let pr_title = signal(String::new());
    let pr_body = signal(String::new());
    let pr_draft = signal(false);
    let collapsed_files = signal(BTreeSet::<String>::new());

    let refresh_disabled = move || changes.get().is_some_and(|c| c.loading || c.busy);

    view()
        .test_id("chat-changes-panel")
        .w(px(CHANGES_PANEL_WIDTH))
        .flex_shrink_0()
        .min_h(px(0.0))
        .border_l_1()
        .border_color(palette::divider_color())
        .bg(palette::header_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .px(px(14.0))
                .pt(px(12.0))
                .pb(px(8.0))
                .child(
                    text("Changes")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(dynamic(move || {
                    let branch = changes
                        .get()
                        .and_then(|c| c.status.map(|s| s.branch))
                        .unwrap_or_default();
                    if branch.is_empty() {
                        return view().flex_1().into_element();
                    }
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .child(
                            view()
                                .max_w(px(190.0))
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(palette::tag_pill_bg())
                                .child(
                                    text(branch)
                                        .truncate()
                                        .app_class("font-mono")
                                        .text_size(px(10.5))
                                        .text_color(palette::text_subdued()),
                                ),
                        )
                        .into_element()
                }))
                .child(
                    button()
                        .test_id("chat-changes-refresh")
                        .accessibility_label("Refresh changes")
                        .disabled(refresh_disabled)
                        .on_press(store::refresh_active_chat_changes)
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded(px(6.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .disabled_style(|s| s.opacity(0.4))
                        .child(icons::sync_arrows(palette::text_subdued())),
                )
                .child(
                    button()
                        .test_id("chat-changes-close")
                        .accessibility_label("Hide changes")
                        .on_press(store::toggle_chat_changes)
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded(px(6.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(icons::close_x(palette::text_subdued())),
                ),
        )
        .child(
            scroll().flex_1().min_h(px(0.0)).child(
                view()
                    .px(px(14.0))
                    .pb(px(16.0))
                    .gap(px(12.0))
                    .child(dynamic(move || match changes.get() {
                        Some(data) => changes_panel_body(
                            data,
                            scope,
                            pr_form_open,
                            pr_title,
                            pr_body,
                            pr_draft,
                            collapsed_files,
                        )
                        .into_element(),
                        None => view().into_element(),
                    })),
            ),
        )
}

#[allow(clippy::too_many_arguments)]
fn changes_panel_body(
    data: ActiveChatChanges,
    scope: Signal<ChatDiffScope>,
    pr_form_open: Signal<bool>,
    pr_title: Signal<String>,
    pr_body: Signal<String>,
    pr_draft: Signal<bool>,
    collapsed_files: Signal<BTreeSet<String>>,
) -> impl IntoElement {
    let mut body = view().gap(px(10.0));

    // Action toolbar
    body = body.child(changes_action_bar(
        &data,
        pr_form_open,
        pr_title,
        pr_body,
        pr_draft,
    ));

    // Inline Open PR form
    if pr_form_open.get() {
        body = body.child(pr_form_card(
            &data.default_branch,
            data.busy || data.running,
            pr_form_open,
            pr_title,
            pr_body,
            pr_draft,
        ));
    }

    // PR URL banner
    if let Some(url) = data.pr_url.clone() {
        body = body.child(
            view()
                .test_id("chat-pr-link-card")
                .p(px(10.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::intake_banner_border())
                .bg(palette::intake_banner_bg())
                .gap(px(6.0))
                .child(
                    text("Pull request ready")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::link_blue()),
                )
                .child(
                    text(url)
                        .selectable(true)
                        .app_class("font-mono")
                        .text_size(px(11.0))
                        .text_color(palette::text_secondary()),
                )
                .child(
                    button()
                        .test_id("chat-pr-open-link")
                        .accessibility_label("Open pull request in browser")
                        .on_press(store::open_active_chat_pr_url)
                        .self_start()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(icons::external_link(palette::link_blue()))
                        .child(
                            text("Open in Browser")
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                ),
        );
    }

    // Feedback & error callouts
    if let Some(feedback) = data.feedback.clone() {
        body = body.child(
            view()
                .test_id("chat-changes-feedback")
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::status_success_bg())
                .child(
                    text(feedback)
                        .selectable(true)
                        .text_size(px(11.5))
                        .text_color(palette::success_text()),
                ),
        );
    }

    if let Some(error) = data.error.clone() {
        body = body.child(
            view()
                .test_id("chat-changes-error")
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::pill_error_border())
                .bg(palette::pill_error_bg())
                .child(
                    text(error)
                        .selectable(true)
                        .text_size(px(11.5))
                        .text_color(palette::pill_error_text()),
                ),
        );
    }

    let Some(status) = data.status else {
        let msg = if data.loading {
            "Checking git status…".to_owned()
        } else if data.is_worktree && !data.working_dir.is_dir() {
            "The worktree is created when you send the first message.".to_owned()
        } else {
            "No git status loaded yet.".to_owned()
        };
        return body.child(
            text(msg)
                .test_id("chat-changes-empty")
                .text_size(px(12.0))
                .text_color(palette::text_subdued()),
        );
    };

    // Commits ahead section
    if status.commits_ahead > 0 {
        body = body.child(commits_ahead_card(&status));
    }

    // Scope switcher when both uncommitted and committed branch diffs exist
    let effective_scope = if status.has_uncommitted_changes() && status.commits_ahead > 0 {
        body = body.child(diff_scope_switcher(&status, scope));
        scope.get()
    } else if status.has_uncommitted_changes() {
        ChatDiffScope::Uncommitted
    } else if status.commits_ahead > 0 {
        ChatDiffScope::Branch
    } else {
        ChatDiffScope::Uncommitted
    };

    let (diffs, add_total, del_total, section_label) = match effective_scope {
        ChatDiffScope::Uncommitted => (
            &status.uncommitted_diffs,
            status.uncommitted_additions(),
            status.uncommitted_deletions(),
            "Uncommitted changes",
        ),
        ChatDiffScope::Branch => (
            &status.committed_diffs,
            status.committed_additions(),
            status.committed_deletions(),
            "Branch diff",
        ),
    };

    if diffs.is_empty() {
        return body.child(
            view()
                .test_id("chat-changes-empty")
                .p(px(16.0))
                .rounded(px(9.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_bg())
                .items_center()
                .child(
                    text("Working tree is clean.")
                        .text_size(px(12.0))
                        .text_color(palette::text_subdued()),
                ),
        );
    }

    let collapsed = collapsed_files.get();
    let all_collapsed = diffs.iter().all(|f| collapsed.contains(&f.path));
    let all_paths: Vec<String> = diffs.iter().map(|f| f.path.clone()).collect();
    let toggle_all_label = if all_collapsed {
        "Expand all"
    } else {
        "Collapse all"
    };

    let file_noun = if diffs.len() == 1 { "file" } else { "files" };
    // A summary too long for the panel beside Collapse all, as a large diff's counts make it, is
    // cut with an ellipsis before them; the counts and the button stay whole (BRUK-239).
    body = body.child(
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .pt(px(2.0))
            .child(
                view()
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        text(format!("{section_label} · {} {file_noun}", diffs.len()))
                            .shrink_and_truncate()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_subdued()),
                    )
                    .child(
                        text(format!("+{add_total}"))
                            .flex_shrink_0()
                            .app_class("font-mono")
                            .tabular_nums()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::diff_add_text()),
                    )
                    .child(
                        text(format!("−{del_total}"))
                            .flex_shrink_0()
                            .app_class("font-mono")
                            .tabular_nums()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::diff_del_text()),
                    ),
            )
            .child(
                button()
                    .test_id("chat-diff-toggle-all")
                    .accessibility_label(toggle_all_label)
                    .on_press(move || {
                        collapsed_files.update(|set| {
                            if all_collapsed {
                                for path in &all_paths {
                                    set.remove(path);
                                }
                            } else {
                                for path in &all_paths {
                                    set.insert(path.clone());
                                }
                            }
                        });
                    })
                    .px(px(6.5))
                    .py(px(2.5))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::control_bg())
                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                    .child(
                        text(toggle_all_label)
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_secondary()),
                    ),
            ),
    );

    for file in diffs {
        let is_untracked = effective_scope == ChatDiffScope::Uncommitted
            && status.untracked_paths.contains(&file.path);
        let is_collapsed = collapsed.contains(&file.path);
        body = body.child(chat_diff_file_card(
            file,
            is_untracked,
            is_collapsed,
            collapsed_files,
        ));
    }

    body
}

fn changes_action_bar(
    data: &ActiveChatChanges,
    pr_form_open: Signal<bool>,
    pr_title: Signal<String>,
    pr_body: Signal<String>,
    pr_draft: Signal<bool>,
) -> impl IntoElement {
    let status = data.status.as_ref();
    let has_uncommitted = status.is_some_and(ChatGitStatus::has_uncommitted_changes);
    let can_open_pr = status.is_some_and(ChatGitStatus::can_open_pr);
    let has_any = status.is_some_and(ChatGitStatus::has_any_changes);
    let locked = data.busy || data.running;
    let default_pr_title = data.title.clone();
    let default_draft = data.open_prs_as_draft;
    let working_dir = data.working_dir.clone();

    let mut row = view().flex_row().flex_wrap().items_center().gap(px(6.0));

    // Commit button — asks the chat's agent to review and commit the uncommitted changes.
    row = row.child(action_chip_button(
        "chat-changes-commit-btn",
        "Commit",
        false,
        !has_uncommitted || locked,
        icons::git_commit(palette::text_secondary()),
        move || {
            pr_form_open.set(false);
            store::ask_agent_to_commit_active_chat();
        },
    ));

    // Open PR button (worktree or feature branch)
    let show_pr = data.is_worktree || can_open_pr;
    if show_pr {
        row = row.child(action_chip_button(
            "chat-changes-pr-toggle",
            "Open PR",
            pr_form_open.get(),
            !can_open_pr || locked,
            icons::git_pr(palette::text_secondary()),
            move || {
                let next = !pr_form_open.get_untracked();
                pr_form_open.set(next);
                if next {
                    if pr_title.get_untracked().trim().is_empty() {
                        pr_title.set(default_pr_title.clone());
                    }
                    pr_body.set(String::new());
                    pr_draft.set(default_draft);
                }
            },
        ));
    }

    // Apply to Checkout (worktree chats only)
    if data.is_worktree {
        row = row.child(action_chip_button(
            "chat-changes-apply-btn",
            "Apply to Checkout",
            false,
            !has_any || locked,
            icons::download_tray(palette::text_secondary()),
            store::apply_active_chat_to_checkout,
        ));
    }

    // Open in Terminal
    row = row.child(action_chip_button(
        "chat-changes-terminal-btn",
        "Terminal",
        false,
        !working_dir.is_dir(),
        icons::terminal_prompt(palette::text_secondary()),
        store::open_active_chat_in_terminal,
    ));

    // Reveal in Finder
    let finder_dir = working_dir.clone();
    row = row.child(action_chip_button(
        "chat-changes-finder-btn",
        "Finder",
        false,
        !working_dir.is_dir(),
        icons::folder(palette::text_secondary()),
        move || {
            let shown = finder_dir.clone();
            let answer = nsh_core::element::reveal_path(shown.clone());
            spawn(async move {
                if answer.await.is_err() {
                    store::set_status_message(format!(
                        "Could not show '{}' in Finder.",
                        shown.display()
                    ));
                }
            });
        },
    ));

    row
}

fn action_chip_button(
    test_id: &'static str,
    label: &'static str,
    active: bool,
    disabled: bool,
    icon: impl IntoElement,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .accessibility_label(label)
        .disabled(disabled)
        .on_press(on_press)
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .h(px(27.0))
        .px(px(8.5))
        .rounded(px(6.5))
        .border_1()
        .border_color(if active {
            palette::card_selected_border()
        } else {
            palette::border_color()
        })
        .bg(if active {
            palette::card_selected_bg()
        } else {
            palette::control_bg()
        })
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .disabled_style(|s| s.opacity(0.42))
        .child(icon)
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

fn pr_form_card(
    base_branch: &str,
    disabled: bool,
    pr_form_open: Signal<bool>,
    pr_title: Signal<String>,
    pr_body: Signal<String>,
    pr_draft: Signal<bool>,
) -> impl IntoElement {
    let submit = move || {
        let title = pr_title.get_untracked();
        if title.trim().is_empty() {
            return;
        }
        let body = pr_body.get_untracked();
        let draft = pr_draft.get_untracked();
        pr_form_open.set(false);
        store::open_active_chat_pr(title, body, draft);
    };

    view()
        .test_id("chat-pr-form")
        .p(px(10.0))
        .rounded(px(8.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .gap(px(8.0))
        .child(
            text(format!("Push branch & open PR into {base_branch}"))
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            input()
                .test_id("chat-pr-title-input")
                .value(move || pr_title.get())
                .placeholder("Pull request title")
                .on_change(move |v: &str| pr_title.set(v.to_owned()))
                .on_submit(move |_: &str| submit())
                .h(px(30.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .text_size(px(12.0))
                .text_color(palette::text_primary()),
        )
        .child(
            input()
                .test_id("chat-pr-body-input")
                .value(move || pr_body.get())
                .placeholder("Description (optional)")
                .on_change(move |v: &str| pr_body.set(v.to_owned()))
                .h(px(30.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .text_size(px(12.0))
                .text_color(palette::text_primary()),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    button()
                        .test_id("chat-pr-draft-toggle")
                        .accessibility_label("Open as draft pull request")
                        .on_press(move || pr_draft.set(!pr_draft.get_untracked()))
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .px(px(7.0))
                        .py(px(3.5))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(move || {
                            if pr_draft.get() {
                                palette::card_selected_border()
                            } else {
                                palette::border_color()
                            }
                        })
                        .bg(move || {
                            if pr_draft.get() {
                                palette::card_selected_bg()
                            } else {
                                palette::control_bg()
                            }
                        })
                        .child(
                            text(move || {
                                if pr_draft.get() {
                                    "✓ Draft PR"
                                } else {
                                    "Draft PR"
                                }
                            })
                            .text_size(px(11.0))
                            .text_color(palette::text_secondary()),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            button()
                                .accessibility_label("Cancel pull request")
                                .on_press(move || pr_form_open.set(false))
                                .px(px(9.0))
                                .py(px(4.5))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(palette::subtle_surface_bg()))
                                .child(
                                    text("Cancel")
                                        .text_size(px(11.5))
                                        .text_color(palette::text_secondary()),
                                ),
                        )
                        .child(
                            button()
                                .test_id("chat-pr-submit")
                                .accessibility_label("Push and open pull request")
                                .disabled(move || disabled || pr_title.get().trim().is_empty())
                                .on_press(submit)
                                .px(px(10.0))
                                .py(px(4.5))
                                .rounded(px(6.0))
                                .bg(palette::nav_active_bg())
                                .disabled_style(|s| s.opacity(0.45))
                                .child(
                                    text("Push & Open PR")
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette::nav_active_fg()),
                                ),
                        ),
                ),
        )
}

fn commits_ahead_card(status: &ChatGitStatus) -> impl IntoElement {
    let noun = if status.commits_ahead == 1 {
        "commit"
    } else {
        "commits"
    };
    let mut card = view()
        .test_id("chat-changes-commits")
        .rounded(px(8.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(
            view()
                .px(px(10.0))
                .py(px(6.5))
                .bg(palette::card_inset_bg())
                .border_b_1()
                .border_color(palette::divider_color())
                .child(
                    text(format!(
                        "{} {noun} ahead of {}",
                        status.commits_ahead, status.base_branch
                    ))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_secondary()),
                ),
        );

    let mut list = view().px(px(10.0)).py(px(6.0)).gap(px(4.0));
    for commit in status.commits.iter().take(6) {
        list = list.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .child(
                    text(commit.short_sha.clone())
                        .app_class("font-mono")
                        .text_size(px(10.5))
                        .text_color(palette::link_blue()),
                )
                .child(
                    text(commit.subject.clone())
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(palette::text_primary()),
                ),
        );
    }
    if status.commits_ahead > 6 {
        list = list.child(
            text(format!("+{} more", status.commits_ahead - 6))
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        );
    }
    card = card.child(list);
    card
}

fn diff_scope_switcher(status: &ChatGitStatus, scope: Signal<ChatDiffScope>) -> impl IntoElement {
    let active = scope.get();
    view()
        .flex_row()
        .p(px(2.5))
        .rounded(px(7.0))
        .bg(palette::segmented_track_bg())
        .gap(px(2.0))
        .child(scope_segment_button(
            "chat-diff-scope-uncommitted",
            format!("Uncommitted ({})", status.uncommitted_file_count()),
            active == ChatDiffScope::Uncommitted,
            move || scope.set(ChatDiffScope::Uncommitted),
        ))
        .child(scope_segment_button(
            "chat-diff-scope-branch",
            format!("Branch ({})", status.committed_file_count()),
            active == ChatDiffScope::Branch,
            move || scope.set(ChatDiffScope::Branch),
        ))
}

fn scope_segment_button(
    test_id: &'static str,
    label: String,
    selected: bool,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .accessibility_label(label.clone())
        .on_press(on_press)
        .flex_1()
        .h(px(24.0))
        .rounded(px(5.5))
        .items_center()
        .justify_center()
        .bg(if selected {
            palette::control_bg()
        } else {
            AdaptiveColor::TRANSPARENT
        })
        .child(
            text(label)
                .text_size(px(11.0))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if selected {
                    palette::text_primary()
                } else {
                    palette::text_subdued()
                }),
        )
}

fn chat_diff_file_card(
    file: &DiffFileChange,
    is_untracked: bool,
    collapsed: bool,
    collapsed_files: Signal<BTreeSet<String>>,
) -> impl IntoElement {
    let toggle_path = file.path.clone();
    let mut card = view()
        .test_id("chat-diff-file-card")
        .rounded(px(8.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(
            button()
                .accessibility_label(format!("Toggle diff for {}", file.path))
                .on_press(move || {
                    collapsed_files.update(|set| {
                        if !set.remove(&toggle_path) {
                            set.insert(toggle_path.clone());
                        }
                    });
                })
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(10.0))
                .py(px(7.5))
                .bg(palette::card_inset_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(if collapsed {
                            icons::chevron_right(palette::text_muted()).into_element()
                        } else {
                            icons::chevron_down(palette::text_muted()).into_element()
                        })
                        .child(
                            text(file.path.clone())
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .app_class("font-mono")
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(when(
                            move || is_untracked,
                            || {
                                view()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(palette::status_success_bg())
                                    .child(
                                        text("New")
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette::success_text()),
                                    )
                            },
                        )),
                )
                .child(
                    view()
                        .flex_shrink_0()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            text(format!("+{}", file.additions))
                                .app_class("font-mono")
                                .tabular_nums()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::diff_add_text()),
                        )
                        .child(
                            text(format!("−{}", file.deletions))
                                .app_class("font-mono")
                                .tabular_nums()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::diff_del_text()),
                        ),
                ),
        );

    if !collapsed {
        let mut lines_col = view();
        if !file.hunk_header.is_empty() {
            lines_col = lines_col.child(
                text(file.hunk_header.clone())
                    .px(px(10.0))
                    .py(px(2.5))
                    .app_class("font-mono")
                    .text_size(px(10.5))
                    .text_color(palette::text_muted()),
            );
        }
        for line in &file.lines {
            let (prefix, bg, fg) = match line.kind {
                DiffLineKind::Context => {
                    (" ", AdaptiveColor::TRANSPARENT, palette::text_secondary())
                }
                DiffLineKind::Added => ("+", palette::diff_add_bg(), palette::diff_add_text()),
                DiffLineKind::Removed => ("-", palette::diff_del_bg(), palette::diff_del_text()),
            };
            lines_col = lines_col.child(
                view().px(px(10.0)).py(px(1.5)).bg(bg).child(
                    text(format!("{prefix}{}", line.text))
                        .selectable(true)
                        .app_class("font-mono")
                        .text_size(px(11.0))
                        .text_color(fg),
                ),
            );
        }
        // Each line stays whole, a lockfile's hash or a minified line too, and the lines scroll
        // sideways to the end of one wider than the card (BRUK-239).
        card = card.child(
            view()
                .border_t_1()
                .border_color(palette::divider_color())
                .py(px(5.0))
                .child(mono_block(lines_col).test_id("chat-diff-lines")),
        );
    }

    card
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chat_cost_says_when_it_covers_only_some_replies() {
        assert_eq!(chat_cost_text(0, false, false), None);
        assert_eq!(chat_cost_text(8, false, false).as_deref(), Some("$0.08"));
        assert_eq!(chat_cost_text(8, true, false).as_deref(), Some("~$0.08"));
        // Codex reports no cost: its replies' tokens count, and the cost says what it covers.
        assert_eq!(
            chat_cost_text(8, false, true).as_deref(),
            Some("$0.08 for the replies that reported a cost")
        );
        assert_eq!(
            chat_cost_text(0, false, true).as_deref(),
            Some("no cost reported")
        );
    }

    #[test]
    fn the_archived_chats_fold_and_unfold_while_one_is_open() {
        let open = |state: &(bool, Option<String>), viewing: Option<&str>| {
            archived_section_open(state.0, viewing, state.1.as_deref())
        };
        let press = |state: &(bool, Option<String>), viewing: Option<&str>| {
            press_archived_toggle(state.0, viewing.map(str::to_owned), state.1.as_deref())
        };

        // Folded until pressed, and pressing flips it.
        let mut state = (false, None);
        assert!(!open(&state, None));
        state = press(&state, None);
        assert!(open(&state, None));
        state = press(&state, None);
        assert!(!open(&state, None));

        // Opening an archived chat unfolds them, and pressing folds them again.
        assert!(open(&state, Some("a")));
        state = press(&state, Some("a"));
        assert!(!open(&state, Some("a")));
        state = press(&state, Some("a"));
        assert!(open(&state, Some("a")));
        state = press(&state, Some("a"));
        assert!(!open(&state, Some("a")));
        // Another archived chat opening unfolds them; leaving it for a chat that isn't
        // archived folds them.
        assert!(open(&state, Some("b")));
        assert!(!open(&state, None));
    }

    #[test]
    fn the_archived_banner_says_what_became_of_the_worktree() {
        let here = ChatWorktree {
            path: std::env::temp_dir(),
            branch: "agent/chat-here".to_owned(),
            pruned: false,
        };
        let never_made = ChatWorktree {
            path: std::env::temp_dir().join("bruk-test-worktree-never-made"),
            branch: "agent/chat-planned".to_owned(),
            pruned: false,
        };
        let pruned = ChatWorktree {
            branch: "agent/chat-merged".to_owned(),
            pruned: true,
            ..never_made.clone()
        };
        let note =
            |worktree: &ChatWorktree| archived_note(None, ChatWorkspace::Worktree, Some(worktree));

        assert_eq!(
            note(&here),
            "Archived just now. Its worktree on agent/chat-here stays until the branch merges \
             and is pruned. Unarchive to keep chatting."
        );
        assert_eq!(
            note(&pruned),
            "Archived just now: branch agent/chat-merged merged, so its worktree and branch were \
             cleaned up. Unarchive to keep chatting; the next message starts a new worktree."
        );
        let note = note(&never_made);
        assert!(!note.contains("merged"), "{note}");
        assert!(note.contains("no worktree now"), "{note}");
        assert_eq!(
            archived_note(None, ChatWorkspace::Checkout, Some(&pruned)),
            "Archived just now. Unarchive to keep chatting."
        );
    }

    #[test]
    fn relative_times_count_whole_units_since_then() {
        let now = 1_700_000_000;
        for (elapsed, label) in [
            (0, "now"),
            (59, "now"),
            (60, "1m"),
            (3_599, "59m"),
            (3_600, "1h"),
            (86_399, "23h"),
            (86_400, "1d"),
            (3 * 86_400, "3d"),
            // A clock set back before then.
            (-60, "now"),
        ] {
            assert_eq!(relative_time_at(now - elapsed, now), label, "{elapsed}");
        }
        // Times as far apart as there are don't overflow.
        assert_eq!(
            relative_time_at(i64::MIN, i64::MAX),
            format!("{}d", i64::MAX / 86_400)
        );
        assert_eq!(relative_time_at(i64::MAX, i64::MIN), "now");
    }

    #[test]
    fn the_archived_banner_says_how_long_ago_the_chat_was_archived() {
        let now = 1_700_000_000;
        let note = |elapsed: i64| {
            archived_note_at(Some(now - elapsed), ChatWorkspace::Checkout, None, now)
        };
        assert_eq!(note(30), "Archived just now. Unarchive to keep chatting.");
        assert_eq!(note(5 * 60), "Archived 5m ago. Unarchive to keep chatting.");
        assert_eq!(
            note(3 * 3_600),
            "Archived 3h ago. Unarchive to keep chatting."
        );
        assert_eq!(
            note(2 * 86_400),
            "Archived 2d ago. Unarchive to keep chatting."
        );

        let pruned = ChatWorktree {
            path: std::env::temp_dir().join("bruk-test-worktree-archived-ago"),
            branch: "agent/chat-merged".to_owned(),
            pruned: true,
        };
        assert_eq!(
            archived_note_at(
                Some(now - 3_600),
                ChatWorkspace::Worktree,
                Some(&pruned),
                now
            ),
            "Archived 1h ago: branch agent/chat-merged merged, so its worktree and branch were \
             cleaned up. Unarchive to keep chatting; the next message starts a new worktree."
        );
    }
}
