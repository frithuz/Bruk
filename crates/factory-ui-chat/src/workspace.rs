//! Project workspace: the project at a glance (what needs fixing in it, its runs going and held,
//! its items waiting in the Inbox, its work queue, what it used this week and its latest chats),
//! its workflows, Run… for the selected one, its runs, and the inspector of the run selected among
//! them.

use factory_chat::ChatSessionSummary;
use factory_types::current_unix_seconds;
use factory_ui_common::controls::button;
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_common::{
    held_back::{held_back_banner, held_back_pill, notice_banner, state_pill},
    run_form::run_form_card,
    run_status::run_status_color,
};
use factory_ui_kit::{icons, long_text::TextInRow, palette};

/// How tall the run history and inspector are, under the project's workflows.
const RUNS_HEIGHT: f32 = 440.0;
/// How many of the project's items waiting in the Inbox the page lists before saying how many
/// more there are.
const LISTED_INBOX_ITEMS: usize = 5;

pub fn workflow_workspace() -> impl IntoElement {
    view()
        .flex_1()
        .bg(palette::canvas_bg())
        .child(when(
            || store::selected_project().is_none(),
            || {
                view()
                    .test_id("workspace-empty-state")
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .p(px(32.0))
                    .gap(px(10.0))
                    .child(
                        text("No project selected")
                            .text_size(px(17.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_primary()),
                    )
                    .child(
                        text(
                            "Register a local repository to run workflows and inspect run history.",
                        )
                        .text_size(px(13.0))
                        .text_color(palette::text_muted()),
                    )
                    .child(
                        button()
                            .on_press(store::open_register_project)
                            .mt(px(4.0))
                            .h(px(34.0))
                            .px(px(15.0))
                            .rounded(px(8.0))
                            .bg(palette::nav_active_bg())
                            .items_center()
                            .justify_center()
                            .child(
                                text("Register a Project")
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::nav_active_fg()),
                            ),
                    )
            },
        ))
        .child(when(
            || store::selected_project().is_some(),
            || {
                scroll().flex_1().child(
                    view()
                        .test_id("workspace-page")
                        .p(px(18.0))
                        .gap(px(14.0))
                        .child(project_header_card())
                        .child(health_banners())
                        .child(
                            view()
                                .flex_row()
                                .items_stretch()
                                .gap(px(14.0))
                                .child(runs_summary_card())
                                .child(queue_summary_card())
                                .child(usage_summary_card()),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_start()
                                .gap(px(14.0))
                                .child(inbox_card())
                                .child(recent_chats_card()),
                        )
                        .child(workflow_selector_card())
                        .child(
                            view()
                                .h(px(RUNS_HEIGHT))
                                .flex_row()
                                .gap(px(14.0))
                                .child(runs_list_panel())
                                .child(run_inspector_panel()),
                        ),
                )
            },
        ))
}

/// The project's name and checkout, with its Work queue, Workflows, Chats and Project Settings a
/// press away (`workspace-open-work-queue`, `workspace-open-workflows`, `workspace-open-chats`,
/// `workspace-project-settings`).
fn project_header_card() -> impl IntoElement {
    view()
        .test_id("workspace-header")
        .p(px(16.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(3.0))
                .child(
                    text(move || {
                        store::selected_project()
                            .map(|p| p.name)
                            .unwrap_or_else(|| "No project selected".to_owned())
                    })
                    .text_size(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
                )
                .child(
                    text(move || {
                        store::selected_project()
                            .map(|p| p.root_path.display().to_string())
                            .unwrap_or_default()
                    })
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
                ),
        )
        .child(
            view()
                .flex_row()
                .flex_shrink_0()
                .items_center()
                .gap(px(8.0))
                .child(header_link(
                    "workspace-open-work-queue",
                    "Work queue",
                    || {
                        if let Some(id) = store::selected_project_id() {
                            store::open_work_queue_for_project(id);
                        }
                    },
                ))
                .child(header_link("workspace-open-workflows", "Workflows", || {
                    if let Some(id) = store::selected_project_id() {
                        store::open_workflows_for_project(id);
                    }
                }))
                .child(header_link("workspace-open-chats", "Chats", || {
                    if let Some(id) = store::selected_project_id() {
                        store::open_chats_for_project(id);
                    }
                }))
                .child(header_link(
                    "workspace-project-settings",
                    "Project Settings",
                    store::open_project_settings,
                )),
        )
}

/// A button of the project's header that opens one of its pages.
fn header_link<F: Fn() + 'static>(
    test_id: &str,
    label: &str,
    on_press: F,
) -> impl IntoElement + use<F> {
    button()
        .test_id(test_id)
        .accessibility_label(label.to_owned())
        .on_press(on_press)
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .child(
            text(label.to_owned())
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

/// What needs fixing in the project, while something does: definitions that didn't load,
/// workflows held back from new runs, a failed sync with its issue source, and intake rules naming
/// a workflow an issue can't run (`workspace-unloaded-banner`, `workspace-held-back-banner`,
/// `workspace-source-error-banner`, `workspace-intake-banner`).
fn health_banners() -> impl IntoElement {
    let health = computed(store::workspace_health);
    when(
        move || !health.with(store::WorkspaceHealth::is_empty),
        move || {
            dynamic(move || {
                let health = health.get();
                let mut banners = view().test_id("workspace-health").gap(px(10.0));
                for (test_id, label, message) in [
                    ("workspace-unloaded-banner", "Didn't load", health.unloaded),
                    ("workspace-held-back-banner", "Held back", health.held_back),
                    (
                        "workspace-source-error-banner",
                        "Issue sources",
                        health.source_error,
                    ),
                    ("workspace-intake-banner", "Intake", health.intake_problem),
                ] {
                    if let Some(message) = message {
                        banners = banners.child(notice_banner(test_id, label, message));
                    }
                }
                banners.into_element()
            })
        },
    )
}

/// A card summing up one side of the project: what it is, a figure, and lines saying more.
/// Each line's test id is `<test_id>-<suffix>`.
fn summary_card(test_id: &str, label: String, value: String, lines: Vec<(&str, String)>) -> View {
    let mut card = view()
        .test_id(test_id)
        .gap(px(5.0))
        .child(
            text(label)
                .truncate()
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
        .child(
            text(value)
                .test_id(&format!("{test_id}-value"))
                .truncate()
                .text_size(px(22.0))
                .font_weight(FontWeight::BOLD)
                .tabular_nums()
                .text_color(palette::text_primary()),
        );
    for (suffix, line) in lines {
        card = card.child(
            text(line)
                .test_id(&format!("{test_id}-{suffix}"))
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    }
    card
}

/// The frame of a summary card, as the Dashboard's figures have it.
fn summary_frame() -> View {
    view()
        .flex_1()
        .min_w(px(0.0))
        .px(px(14.0))
        .py(px(13.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
}

/// How many of the project's runs go, wait for approval, or are held, as they change. Pressing it
/// opens the project's Run history (`workspace-open-runs-summary`, holding
/// `workspace-runs-summary`, its figure `-value` and `-detail`).
fn runs_summary_card() -> impl IntoElement {
    let counts = computed(store::workspace_run_counts);
    button()
        .test_id("workspace-open-runs-summary")
        .accessibility_label("Open Run history")
        .on_press(open_run_history)
        .flex_1()
        .min_w(px(0.0))
        .px(px(14.0))
        .py(px(13.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(dynamic(move || {
            let counts = counts.get();
            summary_card(
                "workspace-runs-summary",
                "Active & held runs".to_owned(),
                counts.total().to_string(),
                vec![("detail", counts.detail())],
            )
            .into_element()
        }))
}

/// Opens the selected project's Run history.
fn open_run_history() {
    if let Some(id) = store::selected_project_id() {
        store::open_run_history_for_project(id);
    }
}

/// The project's work queue: how many issues are queued, in progress or need someone, its issue
/// source, and whether intake starts its issues by itself. Pressing it opens the Work queue
/// (`workspace-open-queue-summary`, holding `workspace-queue-summary` and its lines `-counts`,
/// `-source` and `-intake`).
fn queue_summary_card() -> impl IntoElement {
    let queue = computed(store::workspace_queue);
    button()
        .test_id("workspace-open-queue-summary")
        .accessibility_label("Open Work queue")
        .on_press(|| {
            if let Some(id) = store::selected_project_id() {
                store::open_work_queue_for_project(id);
            }
        })
        .flex_1()
        .min_w(px(0.0))
        .px(px(14.0))
        .py(px(13.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(dynamic(move || {
            let queue = queue.get();
            let mut lines = vec![
                ("counts", queue.counts_label()),
                ("source", queue.source_label()),
            ];
            if let Some(intake) = queue.intake_label() {
                lines.push(("intake", intake));
            }
            summary_card(
                "workspace-queue-summary",
                "Work queue".to_owned(),
                queue.active().to_string(),
                lines,
            )
            .into_element()
        }))
}

/// What the project used this week, as the Dashboard counts it: its tokens, and what they
/// reported costing, marking agents' own estimates and costs some of it didn't report as the
/// Dashboard does (`workspace-usage-summary`, its lines `-cost` and `-note`).
fn usage_summary_card() -> impl IntoElement {
    let usage = computed(store::workspace_usage);
    summary_frame().child(dynamic(move || {
        let usage = usage.get();
        let mut lines = vec![("cost", usage.cost_label())];
        if let Some(note) = usage.cost_note() {
            lines.push(("note", note.to_owned()));
        }
        summary_card(
            "workspace-usage-summary",
            format!("Usage \u{b7} {}", usage.period_label),
            usage.tokens_label(),
            lines,
        )
        .into_element()
    }))
}

/// A card listing some of the project's things, with `title` and what's beside it.
fn list_card(test_id: &str, title: impl IntoElement, trailing: impl IntoElement) -> View {
    view()
        .test_id(test_id)
        .flex_1()
        .min_w(px(0.0))
        .p(px(14.0))
        .gap(px(8.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(title)
                .child(trailing),
        )
}

/// The project's items waiting in the Inbox, the one waiting longest first: pressing one opens
/// the Inbox on it, and past the first few, a button says how many more there are and opens the
/// Inbox (`workspace-inbox`, `workspace-inbox-empty`, `workspace-inbox-more`). The items keep
/// their rows by id as others come and go.
fn inbox_card() -> impl IntoElement {
    let items = computed(store::workspace_inbox_items);
    let listed = computed(move || {
        items.with(|items| {
            items
                .iter()
                .take(LISTED_INBOX_ITEMS)
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let more = computed(move || items.with(|items| items.len().saturating_sub(LISTED_INBOX_ITEMS)));
    list_card(
        "workspace-inbox",
        text(move || match items.with(Vec::len) {
            0 => "Waiting in Inbox".to_owned(),
            count => format!("Waiting in Inbox \u{b7} {count}"),
        })
        .text_size(px(13.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette::text_primary()),
        view(),
    )
    .child(when(
        move || items.with(Vec::is_empty),
        || {
            text("Nothing from this project waits for you in the Inbox.")
                .test_id("workspace-inbox-empty")
                .text_size(px(12.0))
                .text_color(palette::text_muted())
        },
    ))
    .child(when(
        move || !items.with(Vec::is_empty),
        move || {
            view()
                .gap(px(6.0))
                .child(each(
                    move || listed.get(),
                    |item: &store::WorkspaceInboxItem| item.id.clone(),
                    |item, _| inbox_row(item),
                ))
                .child(when(
                    move || more.get() > 0,
                    move || {
                        button()
                            .test_id("workspace-inbox-more")
                            .accessibility_label("Open Inbox")
                            .on_press(store::open_inbox)
                            .hover(|s| s.opacity(0.8))
                            .active(|s| s.opacity(0.65))
                            .child(
                                text(move || format!("{} more in the Inbox", more.get()))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::link_blue()),
                            )
                    },
                ))
        },
    ))
}

/// One of the project's items waiting in the Inbox: what kind it is, what it asks, where it
/// comes from and how long it has waited. Pressing it opens the Inbox on it. Its test id is
/// `workspace-inbox-item-<id>`.
fn inbox_row(item: ReadSignal<store::WorkspaceInboxItem>) -> impl IntoElement {
    let id = item.with_untracked(|item| item.id.clone());
    let test_id = format!("workspace-inbox-item-{id}");
    button()
        .test_id(&test_id)
        .accessibility_label(move || {
            Some(SharedString::from(format!(
                "Open in Inbox: {}",
                item.with(|item| item.title.clone())
            )))
        })
        .on_press(move || store::open_inbox_for_request(&id))
        .px(px(10.0))
        .py(px(8.0))
        .gap(px(3.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            text(move || item.with(|item| item.title.clone()))
                .truncate()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text(move || {
                item.with(|item| {
                    if item.context.is_empty() {
                        format!("{} \u{b7} {}", item.kind, item.age)
                    } else {
                        format!("{} \u{b7} {} \u{b7} {}", item.kind, item.context, item.age)
                    }
                })
            })
            .truncate()
            .text_size(px(11.0))
            .text_color(palette::workflow_now_amber()),
        )
}

/// The project's latest chats, the most recently active first, each marked while a turn of it
/// runs: pressing one opens it, and New chat opens a fresh one (`workspace-chats`,
/// `workspace-chats-empty`, `workspace-new-chat`).
fn recent_chats_card() -> impl IntoElement {
    let chats = computed(store::workspace_recent_chats);
    list_card(
        "workspace-chats",
        text("Recent chats")
            .text_size(px(13.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_primary()),
        button()
            .test_id("workspace-new-chat")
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
            .bg(palette::control_bg())
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .active(|s| s.opacity(0.8))
            .child(icons::plus(palette::text_secondary()))
            .child(
                text("New chat")
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            ),
    )
    .child(when(
        move || chats.with(Vec::is_empty),
        || {
            text("No chats yet. Start one to ask an agent about this project, or have it make a change.")
                .test_id("workspace-chats-empty")
                .text_size(px(12.0))
                .text_color(palette::text_muted())
        },
    ))
    .child(
        view().gap(px(6.0)).child(each(
            move || chats.get(),
            |chat: &ChatSessionSummary| chat.id.clone(),
            |chat, _| chat_row(chat),
        )),
    )
}

/// One of the project's latest chats: its title, its agent and what it last said, or that it's
/// working while a turn runs. Pressing it opens it. Its test id is `workspace-chat-<id>`, its
/// running mark's `-running` after it.
fn chat_row(chat: ReadSignal<ChatSessionSummary>) -> impl IntoElement {
    let id = chat.get_untracked().id;
    let test_id = format!("workspace-chat-{id}");
    let running_id = format!("{test_id}-running");
    button()
        .test_id(&test_id)
        .accessibility_label(move || Some(SharedString::from(chat.get().title)))
        .on_press(move || store::select_chat(&id))
        .px(px(10.0))
        .py(px(8.0))
        .gap(px(3.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(when(
                    move || chat.with(|chat| chat.status.is_running()),
                    move || {
                        view()
                            .test_id(&running_id)
                            .child(icons::status_running(palette::link_blue()))
                    },
                ))
                .child(
                    text(move || chat.with(|chat| chat.title.clone()))
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            text(move || {
                chat.with(|chat| {
                    if chat.status.is_running() {
                        format!("{} \u{b7} working\u{2026}", chat.agent_label)
                    } else if chat.preview.is_empty() {
                        chat.agent_label.clone()
                    } else {
                        format!("{} \u{b7} {}", chat.agent_label, chat.preview)
                    }
                })
            })
            .truncate()
            .text_size(px(11.0))
            .text_color(palette::text_muted()),
        )
}

/// The project's workflows, from its catalog, and Run… for the one selected
/// (`workspace-workflows`).
fn workflow_selector_card() -> impl IntoElement {
    let picker = computed(store::workspace_workflows);
    view()
        .test_id("workspace-workflows")
        .p(px(16.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .gap(px(10.0))
        .child(
            text("Workflows")
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(workflow_picker(picker))
}

/// The selected project's workflows, from its catalog, each marked when it's switched off or held
/// back, and the selected one's Run…, with a notice for a project with nothing that can run. The
/// banners atop the page say what didn't load.
///
/// Each part reads only what it shows of `picker`, and the workflows keep their cards by id, so
/// what changes elsewhere (a run ending, which draws the project's runs again) leaves the cards
/// and Run… in place, and selecting a workflow changes only how the cards look (BRUK-256).
fn workflow_picker(picker: Memo<store::WorkspaceWorkflows>) -> impl IntoElement {
    let notice = computed(move || picker.with(store::WorkspaceWorkflows::nothing_to_run_notice));
    let workflows = computed(move || picker.with(|picker| picker.workflows.clone()));
    let selected = computed(move || picker.with(|picker| picker.selected.clone()));
    view()
        .gap(px(10.0))
        .child(dynamic(move || {
            notice.get().map(|message| {
                notice_banner("workspace-nothing-to-run-banner", "Nothing to run", message)
            })
        }))
        .child(when(
            move || workflows.with(|workflows| !workflows.is_empty()),
            move || {
                nsh_base::radio_group()
                    .accessibility_label("Workflow to run")
                    .flex_row()
                    .flex_wrap()
                    .items_start()
                    .gap(px(8.0))
                    .child(each(
                        move || workflows.get(),
                        |workflow: &store::WorkspaceWorkflow| workflow.entry.id.clone(),
                        move |workflow, _| workflow_card(workflow, selected),
                    ))
            },
        ))
        .child(selected_workflow_launcher(picker))
}

/// A workflow of the project's catalog: its name, where it comes from, whether it's switched off
/// or held back, and its description, marked while it's `selected`. Pressing it selects it. Its
/// test id is `workspace-workflow-<id>`, its origin badge's `-origin` and its pills' `-off` and
/// `-held` after it.
fn workflow_card(
    workflow: ReadSignal<store::WorkspaceWorkflow>,
    selected: Memo<Option<String>>,
) -> impl IntoElement {
    let id = workflow.with_untracked(|workflow| workflow.entry.id.clone());
    let test_id = format!("workspace-workflow-{id}");
    let is_selected = {
        let id = id.clone();
        move || selected.with(|selected| selected.as_deref() == Some(id.as_str()))
    };
    let (selected_border, selected_bg, selected_hover) =
        (is_selected.clone(), is_selected.clone(), is_selected);
    let select_id = id;
    nsh_base::radio()
        .focus_visible(factory_ui_common::controls::focus_ring)
        .checked(selected_border.clone())
        .test_id(&test_id)
        .accessibility_label(move || {
            Some(SharedString::from(format!(
                "Select workflow {}",
                workflow.with(|workflow| workflow.entry.name.clone())
            )))
        })
        .on_change(move |_: &bool| store::select_workspace_workflow(&select_id))
        .w(px(250.0))
        .p(px(10.0))
        .gap(px(4.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(move || {
            if selected_border() {
                palette::card_selected_border()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if selected_bg() {
                palette::card_selected_bg()
            } else {
                palette::card_inset_bg()
            }
        })
        .hover(move |s| {
            s.bg(move || {
                if selected_hover() {
                    palette::card_selected_bg()
                } else {
                    palette::subtle_surface_bg()
                }
            })
        })
        .active(|s| s.opacity(0.85))
        .child(dynamic(move || {
            workflow.with(|workflow| workflow_card_body(&test_id, workflow))
        }))
}

/// What a workflow's card shows (see [`workflow_card`]): its title, with its origin badge and
/// pills, over its description.
fn workflow_card_body(test_id: &str, workflow: &store::WorkspaceWorkflow) -> [AnyElement; 2] {
    let entry = &workflow.entry;
    // A name too long for the tile wraps onto more lines, and an origin badge too long for it,
    // such as a definition pack's with a long name, is cut with an ellipsis (BRUK-240).
    let mut title = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(
            text(entry.name.clone())
                .shrink_and_wrap()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        );
    if let Some(badge) = entry.origin_badge() {
        title = title.child(
            view()
                .test_id(&format!("{test_id}-origin"))
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_inset_bg())
                .child(
                    text(badge)
                        .shrink_and_truncate()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                ),
        );
    }
    if entry.is_draft {
        title = title.child(state_pill(&format!("{test_id}-draft"), "Draft"));
    } else if workflow.switched_off {
        title = title.child(state_pill(&format!("{test_id}-off"), "Off"));
    }
    if let Some(hold) = &workflow.hold {
        title = title.child(held_back_pill(&format!("{test_id}-held"), hold));
    }
    [
        title.into_element(),
        text(entry.description.clone())
            .text_size(px(11.5))
            .text_color(palette::text_muted())
            .into_element(),
    ]
}

/// The selected workflow's Run…: a button that opens the form its inputs make, which waits while
/// the workflow is switched off or held back, saying why (`workspace-run`, `workspace-run-card`,
/// `workspace-off-banner`, `workspace-held-banner`).
///
/// It's drawn again only when another workflow is selected: what keeps the workflow from starting
/// changes Run… and the banners under it in place.
fn selected_workflow_launcher(picker: Memo<store::WorkspaceWorkflows>) -> impl IntoElement {
    let selected = computed(move || {
        picker.with(|picker| {
            picker
                .selected_workflow()
                .map(|workflow| workflow.entry.id.clone())
        })
    });
    dynamic(move || {
        selected.get().map(|id| {
            let workflow = computed({
                let id = id.clone();
                move || {
                    picker.with(|picker| {
                        picker
                            .workflows
                            .iter()
                            .find(|workflow| workflow.entry.id == id)
                            .cloned()
                    })
                }
            });
            workflow_launcher(id, workflow)
        })
    })
}

/// Run… for the workflow `id`, as `workflow` has it (see [`selected_workflow_launcher`]).
fn workflow_launcher(
    id: String,
    workflow: Memo<Option<store::WorkspaceWorkflow>>,
) -> impl IntoElement {
    let name = computed(move || {
        workflow.with(|workflow| {
            workflow
                .as_ref()
                .map(|workflow| workflow.entry.name.clone())
                .unwrap_or_default()
        })
    });
    let blocked = computed(move || {
        workflow.with(|workflow| {
            !workflow
                .as_ref()
                .is_some_and(store::WorkspaceWorkflow::can_start)
        })
    });
    let off_message = computed(move || {
        workflow.with(|workflow| {
            workflow
                .as_ref()
                .and_then(store::WorkspaceWorkflow::switched_off_message)
        })
    });
    let hold = computed(move || {
        workflow.with(|workflow| workflow.as_ref().and_then(|workflow| workflow.hold.clone()))
    });
    let run_open = computed({
        let id = id.clone();
        move || store::workspace_run_open(&id)
    });
    let inputs = computed({
        let id = id.clone();
        move || store::run_form_inputs(&id)
    });
    let run_id = id.clone();
    view()
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    text(move || name.get())
                        .flex_1()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    button()
                        .test_id("workspace-run")
                        .accessibility_label("Run…")
                        .disabled(move || blocked.get())
                        .disabled_style(|s| s.opacity(0.45))
                        .on_press(move || {
                            if run_open.get_untracked() {
                                store::close_workspace_run_form();
                            } else {
                                store::open_workspace_run_form(&run_id);
                            }
                        })
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(palette::nav_active_bg())
                        .active(|s| s.opacity(0.8))
                        .child(
                            text("Run…")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                ),
        )
        .child(dynamic(move || {
            off_message
                .get()
                .map(|message| notice_banner("workspace-off-banner", "Off", message))
        }))
        .child(dynamic(move || {
            hold.with(|hold| {
                hold.as_ref()
                    .map(|hold| held_back_banner("workspace", hold, None))
            })
        }))
        .child(dynamic(move || {
            if !run_open.get() {
                return None;
            }
            let (name, blocked) = (name.get(), blocked.get());
            inputs.with(|_| ());
            // The form reads the catalog itself, which changes with more than its inputs: `inputs`
            // draws it again when they change.
            Some(untracked(|| {
                run_form_card(
                    "workspace",
                    &id,
                    &name,
                    blocked,
                    store::close_workspace_run_form,
                )
            }))
        }))
}

/// The selected project's runs: those still going, those held before a step and its latest saved
/// ones, newest first, each changing as its run does, and All Runs, which opens the project's Run
/// history (`workspace-runs`, `workspace-runs-empty`, `workspace-runs-all`).
fn runs_list_panel() -> impl IntoElement {
    let runs = computed(store::workspace_runs);
    view()
        .test_id("workspace-runs")
        .w(px(290.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .p(px(14.0))
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text("Workflow runs")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    button()
                        .test_id("workspace-runs-all")
                        .accessibility_label("All runs")
                        .on_press(open_run_history)
                        .hover(|s| s.opacity(0.8))
                        .active(|s| s.opacity(0.65))
                        .child(
                            text("All Runs")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::link_blue()),
                        ),
                ),
        )
        .child(
            scroll().flex_1().child(
                view()
                    .gap(px(8.0))
                    .child(when(
                        move || runs.with(Vec::is_empty),
                        || {
                            text("No runs yet. Runs of this project's workflows show here as they start.")
                                .test_id("workspace-runs-empty")
                                .text_size(px(12.0))
                                .text_color(palette::text_muted())
                        },
                    ))
                    .child(each(
                        move || runs.get(),
                        |run: &store::ProjectRun| run.id.clone(),
                        |run, _| run_row(run),
                    )),
            ),
        )
}

/// One of the project's runs: its number, workflow and status, what it says of itself, when it
/// started and how long it took, and what it used. Pressing it selects it, for the inspector beside
/// the list. Its test id is `workspace-run-row-<number>`, its status's `-status` after it.
fn run_row(run: ReadSignal<store::ProjectRun>) -> impl IntoElement {
    let first = run.get_untracked();
    let test_id = format!("workspace-run-row-{}", first.run_number);
    let id = first.id.clone();
    let selected_id = first.id;
    let is_selected =
        move || store::selected_workspace_run_id().as_deref() == Some(selected_id.as_str());
    let is_selected_bg = is_selected.clone();
    button()
        .test_id(&test_id)
        .accessibility_label(format!(
            "Select run #{} {}",
            first.run_number, first.workflow_name
        ))
        .on_press(move || store::select_workspace_run(&id))
        .p(px(10.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(move || {
            if is_selected() {
                palette::card_selected_border()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if is_selected_bg() {
                palette::card_selected_bg()
            } else {
                palette::card_inset_bg()
            }
        })
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .gap(px(4.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(move || {
                        run.with(|run| format!("#{} {}", run.run_number, run.workflow_name))
                    })
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
                )
                .child(
                    text(move || run.with(store::ProjectRun::status_label))
                        .test_id(&format!("{test_id}-status"))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || run.with(|run| run_status_color(run.state))),
                ),
        )
        .child(when(
            move || run.with(|run| !run.summary.is_empty()),
            move || {
                text(move || run.with(|run| run.summary.clone()))
                    .text_size(px(11.5))
                    .text_color(palette::text_secondary())
            },
        ))
        .child(
            text(move || {
                run.with(|run| {
                    let timing = run.timing_label(current_unix_seconds());
                    match run.usage_label() {
                        Some(usage) => format!("{timing} · {usage}"),
                        None => timing,
                    }
                })
            })
            .text_size(px(11.0))
            .tabular_nums()
            .text_color(palette::text_muted()),
        )
}

/// The run selected among the project's runs (BRUK-222): its number, workflow and status, what it
/// says of itself, its issue and branch, when it started and how long it took, what it used, how
/// far it got, why it's held and the gates it waits at, its steps, and what can be done with it
/// (`workspace-inspector`, `workspace-inspector-empty` while none is selected).
///
/// It's drawn again only when another run is selected: as the run goes, what it says changes in
/// place, and each of its actions comes and goes on its own, so the others stay (BRUK-256).
fn run_inspector_panel() -> impl IntoElement {
    let inspected = computed(store::workspace_run_inspector);
    let inspected_id = computed(move || {
        inspected.with(|inspected| inspected.as_ref().map(|inspected| inspected.run.id.clone()))
    });
    view()
        .test_id("workspace-inspector")
        .flex_1()
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .p(px(16.0))
        .gap(px(14.0))
        .child(
            text("Run inspector")
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(scroll().flex_1().child(dynamic(move || {
            match inspected_id.get() {
                Some(id) => inspected_run(id, inspected).into_element(),
                None => text("Select a run to see how it's going and what it waits for.")
                    .test_id("workspace-inspector-empty")
                    .text_size(px(12.5))
                    .text_color(palette::text_muted())
                    .into_element(),
            }
        })))
}

/// What the inspector says of the run it shows, before its actions.
#[derive(Clone, Debug, PartialEq)]
struct InspectorLines {
    title: String,
    status: String,
    state: factory_workflows::RunExecutionState,
    summary: String,
    source: Option<String>,
    timing: String,
    usage: Option<String>,
    progress: Option<String>,
    /// Why it's held: its state's label and the message.
    held: Option<(String, String)>,
    waiting: Option<String>,
    inbox: Option<String>,
}

impl InspectorLines {
    fn of(inspected: &store::InspectedRun) -> Self {
        let run = &inspected.run;
        Self {
            title: format!("Run #{} \u{b7} {}", run.run_number, run.workflow_name),
            status: run.status_label().to_owned(),
            state: run.state,
            summary: run.summary.clone(),
            source: run.source_label(),
            timing: run.timing_label(current_unix_seconds()),
            usage: run.usage_label(),
            progress: inspected.progress_label(),
            held: inspected
                .held
                .as_ref()
                .map(|held| (held.state.label().to_owned(), held.message.clone())),
            waiting: inspected.waiting_label(),
            inbox: inspected
                .inbox_request
                .as_ref()
                .map(|request| format!("Waiting in the Inbox: {}", request.title)),
        }
    }
}

/// What the inspector shows of run `id`, as `inspected` has it, each part with its test id:
/// `workspace-inspector-title`, `-status`, `-summary`, `-source` (its issue and branch),
/// `-timing`, `-usage`, `-progress`, `-held`, `-waiting`, `-inbox` and `-steps`, and its
/// actions ([`inspector_actions`]).
fn inspected_run(id: String, inspected: Memo<Option<store::InspectedRun>>) -> impl IntoElement {
    let lines =
        computed(move || inspected.with(|inspected| inspected.as_ref().map(InspectorLines::of)));
    let steps = computed(move || {
        inspected.with(|inspected| {
            inspected
                .as_ref()
                .map(|inspected| (inspected.steps.clone(), inspected.active_step))
                .unwrap_or_default()
        })
    });
    view()
        .gap(px(10.0))
        .child(dynamic(move || {
            lines
                .with(|lines| lines.as_ref().map(inspector_lines))
                .unwrap_or_default()
        }))
        .child(inspector_actions(id, inspected))
        .child(factory_ui_common::audit::panel(
            store::selected_workspace_run_id,
            move || inspected.with(|r| r.as_ref().map(|run| run.run.state)),
        ))
        .child(factory_ui_common::telemetry::actions(
            store::telemetry::Selection::Workspace,
        ))
        .child(dynamic(move || {
            steps.with(|(steps, active_step)| inspector_steps(steps, *active_step))
        }))
}

/// What the inspector says of a run before its actions (see [`inspected_run`]).
fn inspector_lines(lines: &InspectorLines) -> Vec<AnyElement> {
    let mut body = vec![
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                text(lines.title.clone())
                    .test_id("workspace-inspector-title")
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
            )
            .child(
                text(lines.status.clone())
                    .test_id("workspace-inspector-status")
                    .flex_shrink_0()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(run_status_color(lines.state)),
            )
            .into_element(),
    ];
    if !lines.summary.is_empty() {
        body.push(
            text(lines.summary.clone())
                .test_id("workspace-inspector-summary")
                .selectable(true)
                .text_size(px(12.0))
                .text_color(palette::text_secondary())
                .into_element(),
        );
    }
    if let Some(source) = &lines.source {
        body.push(inspector_line("workspace-inspector-source", source.clone()).into_element());
    }
    body.push(inspector_line("workspace-inspector-timing", lines.timing.clone()).into_element());
    if let Some(usage) = &lines.usage {
        body.push(inspector_line("workspace-inspector-usage", usage.clone()).into_element());
    }
    if let Some(progress) = &lines.progress {
        body.push(inspector_line("workspace-inspector-progress", progress.clone()).into_element());
    }
    if let Some((state, message)) = &lines.held {
        body.push(
            view()
                .test_id("workspace-inspector-held")
                .gap(px(4.0))
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::pill_warning_border())
                .bg(palette::pill_warning_bg())
                .child(
                    text(state.clone())
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_warning_text()),
                )
                .child(
                    text(message.clone())
                        .selectable(true)
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                )
                .into_element(),
        );
    }
    if let Some(waiting) = &lines.waiting {
        body.push(
            text(waiting.clone())
                .test_id("workspace-inspector-waiting")
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::workflow_now_amber())
                .into_element(),
        );
    }
    if let Some(inbox) = &lines.inbox {
        body.push(inspector_line("workspace-inspector-inbox", inbox.clone()).into_element());
    }
    body
}

/// The inspected run's steps, the one at `active_step` marked, while it has any.
fn inspector_steps(steps: &[store::InspectedStep], active_step: usize) -> Option<AnyElement> {
    if steps.is_empty() {
        return None;
    }
    let mut list = view().test_id("workspace-inspector-steps").gap(px(3.0));
    for (index, step) in steps.iter().enumerate() {
        list = list.child(
            text(format!(
                "{}. {} \u{b7} {}",
                index + 1,
                step.title,
                step.status.label()
            ))
            .text_size(px(12.0))
            .text_color(if index == active_step {
                palette::text_primary()
            } else {
                palette::text_secondary()
            }),
        );
    }
    Some(list.into_element())
}

/// A line of what the inspector says of the run selected, with test id `test_id`.
fn inspector_line(test_id: &str, line: String) -> impl IntoElement + use<> {
    text(line)
        .test_id(test_id)
        .text_size(px(12.0))
        .tabular_nums()
        .text_color(palette::text_secondary())
}

/// What can be done with a run in the inspector, beside Open Run, which always can.
#[derive(Clone, Debug, Default, PartialEq)]
struct InspectorActions {
    /// Resume's test id and label, while the run can resume: Retry Step for one held at its step.
    resume: Option<(&'static str, &'static str)>,
    review_change: bool,
    resolve_conflict: bool,
    restart_fresh: bool,
    /// The Inbox item Review in Inbox opens, while one waits.
    review: Option<String>,
    stop: bool,
}

impl InspectorActions {
    fn of(inspected: &store::InspectedRun) -> Self {
        let held = inspected.held.as_ref();
        Self {
            resume: held.filter(|held| held.can_resume).map(|held| {
                if held.retries_checkout {
                    ("workspace-inspector-retry-checkout", "Retry Checkout")
                } else if held.retries_step {
                    ("workspace-inspector-retry-step", "Retry Step")
                } else {
                    ("workspace-inspector-resume", "Resume")
                }
            }),
            review_change: held.is_some_and(|held| held.offers_keep_or_undo),
            resolve_conflict: held.is_some_and(|held| !held.keep_lane_versions.is_empty()),
            restart_fresh: held.is_some_and(|held| held.offers_restart_fresh),
            review: inspected
                .inbox_request
                .as_ref()
                .map(|request| request.id.clone()),
            stop: inspected.can_stop(),
        }
    }
}

/// What can be done with run `id`, as `inspected` has it: Open Run, which opens it in the run
/// view; for one still going, Stop Run; for one held before a step, Resume (Retry Step for one held
/// at its step), Restart Fresh and Stop Run, as its run view offers them, or Review Change and
/// Resolve Conflict, which open it in the run view, where a change to the agents' settings and a
/// merge conflict are looked at; and Review in Inbox, for one waiting there. Each comes and goes on
/// its own, as the run changes. Test ids `workspace-inspector-open`, `-stop`, `-resume`,
/// `-retry-step`, `-restart-fresh`, `-review-change`, `-resolve-conflict` and `-review`.
fn inspector_actions(id: String, inspected: Memo<Option<store::InspectedRun>>) -> impl IntoElement {
    let actions = computed(move || {
        inspected.with(|inspected| {
            inspected
                .as_ref()
                .map(InspectorActions::of)
                .unwrap_or_default()
        })
    });
    let resume = computed(move || actions.with(|actions| actions.resume));
    let review = computed(move || actions.with(|actions| actions.review.clone()));
    let run = move || id.clone();
    let (open_id, resume_id, change_id, conflict_id, fresh_id, stop_id) =
        (run(), run(), run(), run(), run(), run());
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(inspector_button(
            "workspace-inspector-open",
            "Open Run",
            InspectorButton::Primary,
            move || store::open_workspace_run(&open_id),
        ))
        .child(dynamic(move || {
            resume.get().map(|(test_id, label)| {
                let id = resume_id.clone();
                inspector_button(test_id, label, InspectorButton::Primary, move || {
                    store::resume_held_run(&id);
                })
            })
        }))
        .child(when(
            move || actions.with(|actions| actions.review_change),
            move || {
                let id = change_id.clone();
                inspector_button(
                    "workspace-inspector-review-change",
                    "Review Change",
                    InspectorButton::Plain,
                    move || store::open_workspace_run(&id),
                )
            },
        ))
        .child(when(
            move || actions.with(|actions| actions.resolve_conflict),
            move || {
                let id = conflict_id.clone();
                inspector_button(
                    "workspace-inspector-resolve-conflict",
                    "Resolve Conflict",
                    InspectorButton::Plain,
                    move || store::open_workspace_run(&id),
                )
            },
        ))
        .child(when(
            move || actions.with(|actions| actions.restart_fresh),
            move || {
                let id = fresh_id.clone();
                inspector_button(
                    "workspace-inspector-restart-fresh",
                    "Restart Fresh",
                    InspectorButton::Plain,
                    move || store::restart_held_run_fresh(&id),
                )
            },
        ))
        .child(dynamic(move || {
            review.get().map(|request_id| {
                inspector_button(
                    "workspace-inspector-review",
                    "Review in Inbox",
                    InspectorButton::Plain,
                    move || store::open_inbox_for_request(&request_id),
                )
            })
        }))
        .child(when(
            move || actions.with(|actions| actions.stop),
            move || {
                let id = stop_id.clone();
                inspector_button(
                    "workspace-inspector-stop",
                    "Stop Run",
                    InspectorButton::Destructive,
                    move || {
                        store::stop_workflow_run_by_id(&id);
                    },
                )
            },
        ))
}

/// How an inspector button looks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum InspectorButton {
    Primary,
    Plain,
    Destructive,
}

fn inspector_button<F: Fn() + 'static>(
    test_id: &str,
    label: &str,
    look: InspectorButton,
    on_press: F,
) -> impl IntoElement + use<F> {
    let primary = look == InspectorButton::Primary;
    let label_color = match look {
        InspectorButton::Primary => palette::nav_active_fg(),
        InspectorButton::Plain => palette::text_primary(),
        InspectorButton::Destructive => palette::destructive_text(),
    };
    button()
        .test_id(test_id)
        .accessibility_label(label.to_owned())
        .on_press(on_press)
        .px(px(11.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(if primary {
            palette::nav_active_bg()
        } else {
            palette::border_color()
        })
        .bg(if primary {
            palette::nav_active_bg()
        } else {
            palette::control_bg()
        })
        .active(|s| s.opacity(0.8))
        .child(
            text(label.to_owned())
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(label_color),
        )
}
