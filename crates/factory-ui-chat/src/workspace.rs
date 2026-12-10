//! Project workspace: the project at a glance (what needs fixing in it, its runs going and held,
//! its items waiting in the Inbox, its work queue, what it used this week and its latest chats),
//! its workflows, Run… for the selected one, its runs, and the inspector of the run selected among
//! them.

use factory_chat::ChatSessionSummary;
use factory_types::current_unix_seconds;
use nsh_base::button;
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use factory_ui_workflows::held_back::{
    held_back_banner, held_back_pill, notice_banner, state_pill,
};
use factory_ui_workflows::run_form::run_form_card;
use factory_ui_workflows::runs::run_status_color;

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
                        "Issue source",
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
/// Inbox (`workspace-inbox`, `workspace-inbox-empty`, `workspace-inbox-more`).
fn inbox_card() -> impl IntoElement {
    let items = computed(store::workspace_inbox_items);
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
    .child(dynamic(move || {
        let items = items.get();
        if items.is_empty() {
            return text("Nothing from this project waits for you in the Inbox.")
                .test_id("workspace-inbox-empty")
                .text_size(px(12.0))
                .text_color(palette::text_muted())
                .into_element();
        }
        let mut list = view().gap(px(6.0));
        for item in items.iter().take(LISTED_INBOX_ITEMS) {
            list = list.child(inbox_row(item));
        }
        let more = items.len().saturating_sub(LISTED_INBOX_ITEMS);
        if more > 0 {
            list = list.child(
                button()
                    .test_id("workspace-inbox-more")
                    .accessibility_label("Open Inbox")
                    .on_press(store::open_inbox)
                    .hover(|s| s.opacity(0.8))
                    .active(|s| s.opacity(0.65))
                    .child(
                        text(format!("{more} more in the Inbox"))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::link_blue()),
                    ),
            );
        }
        list.into_element()
    }))
}

/// One of the project's items waiting in the Inbox: what kind it is, what it asks, where it
/// comes from and how long it has waited. Pressing it opens the Inbox on it. Its test id is
/// `workspace-inbox-item-<id>`.
fn inbox_row(item: &store::WorkspaceInboxItem) -> impl IntoElement + use<> {
    let id = item.id.clone();
    let meta = if item.context.is_empty() {
        format!("{} \u{b7} {}", item.kind, item.age)
    } else {
        format!("{} \u{b7} {} \u{b7} {}", item.kind, item.context, item.age)
    };
    button()
        .test_id(&format!("workspace-inbox-item-{}", item.id))
        .accessibility_label(format!("Open in Inbox: {}", item.title))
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
            text(item.title.clone())
                .truncate()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text(meta)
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

/// The project's workflows, from its catalog, and Run… for the one selected.
fn workflow_selector_card() -> impl IntoElement {
    view()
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
        .child(dynamic(workflow_picker))
}

/// The selected project's workflows, from its catalog, each marked when it's switched off or held
/// back, and the selected one's Run…, with a notice for a project with nothing that can run. The
/// banners atop the page say what didn't load.
fn workflow_picker() -> AnyElement {
    let picker = store::workspace_workflows();
    let mut body = view().gap(px(10.0));
    if let Some(message) = picker.nothing_to_run_notice() {
        body = body.child(notice_banner(
            "workspace-nothing-to-run-banner",
            "Nothing to run",
            message,
        ));
    }
    if !picker.workflows.is_empty() {
        let mut list = view().flex_row().flex_wrap().items_start().gap(px(8.0));
        for workflow in &picker.workflows {
            let selected = picker.selected.as_deref() == Some(workflow.entry.id.as_str());
            list = list.child(workflow_card(workflow, selected));
        }
        body = body.child(list);
    }
    if let Some(workflow) = picker.selected_workflow() {
        body = body.child(selected_workflow_launcher(workflow));
    }
    body.into_element()
}

/// A workflow of the project's catalog: its name, where it comes from, whether it's switched off
/// or held back, and its description. Pressing it selects it. Its test id is
/// `workspace-workflow-<id>`, its origin badge's `-origin` and its pills' `-off` and `-held`
/// after it.
fn workflow_card(workflow: &store::WorkspaceWorkflow, selected: bool) -> impl IntoElement + use<> {
    let entry = &workflow.entry;
    let test_id = format!("workspace-workflow-{}", entry.id);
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
    if workflow.switched_off {
        title = title.child(state_pill(&format!("{test_id}-off"), "Off"));
    }
    if let Some(hold) = &workflow.hold {
        title = title.child(held_back_pill(&format!("{test_id}-held"), hold));
    }
    let id = entry.id.clone();
    button()
        .test_id(&test_id)
        .accessibility_label(format!("Select workflow {}", entry.name))
        .on_press(move || store::select_workspace_workflow(&id))
        .w(px(250.0))
        .p(px(10.0))
        .gap(px(4.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(if selected {
            palette::card_selected_border()
        } else {
            palette::border_color()
        })
        .bg(if selected {
            palette::card_selected_bg()
        } else {
            palette::card_inset_bg()
        })
        .hover(move |s| {
            if selected {
                s
            } else {
                s.bg(palette::subtle_surface_bg())
            }
        })
        .active(|s| s.opacity(0.85))
        .child(title)
        .child(
            text(entry.description.clone())
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
}

/// The selected workflow's Run…: a button that opens the form its inputs make, which waits while
/// the workflow is switched off or held back, saying why (`workspace-run`, `workspace-run-card`,
/// `workspace-off-banner`, `workspace-held-banner`).
fn selected_workflow_launcher(workflow: &store::WorkspaceWorkflow) -> impl IntoElement + use<> {
    let entry = &workflow.entry;
    let blocked = !workflow.can_start();
    let run_open = store::workspace_run_open(&entry.id);
    let run_id = entry.id.clone();
    let mut launcher = view().gap(px(10.0)).child(
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                text(entry.name.clone())
                    .flex_1()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
            )
            .child(
                button()
                    .test_id("workspace-run")
                    .accessibility_label("Run…")
                    .disabled(blocked)
                    .disabled_style(|s| s.opacity(0.45))
                    .on_press(move || {
                        if run_open {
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
    );
    if let Some(message) = workflow.switched_off_message() {
        launcher = launcher.child(notice_banner("workspace-off-banner", "Off", message));
    }
    if let Some(hold) = &workflow.hold {
        launcher = launcher.child(held_back_banner("workspace", hold, None));
    }
    if run_open {
        launcher = launcher.child(run_form_card(
            "workspace",
            &entry.id,
            &entry.name,
            blocked,
            store::close_workspace_run_form,
        ));
    }
    launcher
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
fn run_inspector_panel() -> impl IntoElement {
    let inspected = computed(store::workspace_run_inspector);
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
            match inspected.get() {
                Some(run) => inspected_run(&run).into_element(),
                None => text("Select a run to see how it's going and what it waits for.")
                    .test_id("workspace-inspector-empty")
                    .text_size(px(12.5))
                    .text_color(palette::text_muted())
                    .into_element(),
            }
        })))
}

/// What the inspector shows of `inspected`, each part with its test id:
/// `workspace-inspector-title`, `-status`, `-summary`, `-source` (its issue and branch),
/// `-timing`, `-usage`, `-progress`, `-held`, `-waiting`, `-inbox` and `-steps`, and its
/// actions ([`inspector_actions`]).
fn inspected_run(inspected: &store::InspectedRun) -> impl IntoElement + use<> {
    let run = &inspected.run;
    let mut body = view().gap(px(10.0)).child(
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                text(format!(
                    "Run #{} \u{b7} {}",
                    run.run_number, run.workflow_name
                ))
                .test_id("workspace-inspector-title")
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
            )
            .child(
                text(run.status_label())
                    .test_id("workspace-inspector-status")
                    .flex_shrink_0()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(run_status_color(run.state)),
            ),
    );
    if !run.summary.is_empty() {
        body = body.child(
            text(run.summary.clone())
                .test_id("workspace-inspector-summary")
                .selectable(true)
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        );
    }
    if let Some(source) = run.source_label() {
        body = body.child(inspector_line("workspace-inspector-source", source));
    }
    body = body.child(inspector_line(
        "workspace-inspector-timing",
        run.timing_label(current_unix_seconds()),
    ));
    if let Some(usage) = run.usage_label() {
        body = body.child(inspector_line("workspace-inspector-usage", usage));
    }
    if let Some(progress) = inspected.progress_label() {
        body = body.child(inspector_line("workspace-inspector-progress", progress));
    }
    if let Some(held) = &inspected.held {
        body = body.child(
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
                    text(held.state.label())
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_warning_text()),
                )
                .child(
                    text(held.message.clone())
                        .selectable(true)
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                ),
        );
    }
    if let Some(waiting) = inspected.waiting_label() {
        body = body.child(
            text(waiting)
                .test_id("workspace-inspector-waiting")
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::workflow_now_amber()),
        );
    }
    if let Some(request) = &inspected.inbox_request {
        body = body.child(inspector_line(
            "workspace-inspector-inbox",
            format!("Waiting in the Inbox: {}", request.title),
        ));
    }
    body = body.child(inspector_actions(inspected));
    if !inspected.steps.is_empty() {
        let mut steps = view().test_id("workspace-inspector-steps").gap(px(3.0));
        for (index, step) in inspected.steps.iter().enumerate() {
            steps = steps.child(
                text(format!(
                    "{}. {} \u{b7} {}",
                    index + 1,
                    step.title,
                    step.status.label()
                ))
                .text_size(px(12.0))
                .text_color(if index == inspected.active_step {
                    palette::text_primary()
                } else {
                    palette::text_secondary()
                }),
            );
        }
        body = body.child(steps);
    }
    body
}

/// A line of what the inspector says of the run selected, with test id `test_id`.
fn inspector_line(test_id: &str, line: String) -> impl IntoElement + use<> {
    text(line)
        .test_id(test_id)
        .text_size(px(12.0))
        .tabular_nums()
        .text_color(palette::text_secondary())
}

/// What can be done with the run selected: Open Run, which opens it in the run view; for one still
/// going, Stop Run; for one held before a step, Resume (Retry Step for one held at its step),
/// Restart Fresh and Stop Run, as its run view offers them, or Review Change and Resolve
/// Conflict, which open it in the run view, where a change to the agents' settings and a merge
/// conflict are looked at; and Review in Inbox, for one waiting there. Test ids
/// `workspace-inspector-open`, `-stop`, `-resume`, `-retry-step`, `-restart-fresh`,
/// `-review-change`, `-resolve-conflict` and `-review`.
fn inspector_actions(inspected: &store::InspectedRun) -> impl IntoElement + use<> {
    let run_id = inspected.run.id.clone();
    let id = run_id.clone();
    let mut actions = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(inspector_button(
            "workspace-inspector-open",
            "Open Run",
            InspectorButton::Primary,
            move || store::open_workspace_run(&id),
        ));
    if let Some(held) = &inspected.held {
        if held.can_resume {
            let (test_id, label) = if held.retries_step {
                ("workspace-inspector-retry-step", "Retry Step")
            } else {
                ("workspace-inspector-resume", "Resume")
            };
            let id = run_id.clone();
            actions = actions.child(inspector_button(
                test_id,
                label,
                InspectorButton::Primary,
                move || store::resume_held_run(&id),
            ));
        }
        if held.offers_keep_or_undo {
            let id = run_id.clone();
            actions = actions.child(inspector_button(
                "workspace-inspector-review-change",
                "Review Change",
                InspectorButton::Plain,
                move || store::open_workspace_run(&id),
            ));
        }
        if !held.keep_lane_versions.is_empty() {
            let id = run_id.clone();
            actions = actions.child(inspector_button(
                "workspace-inspector-resolve-conflict",
                "Resolve Conflict",
                InspectorButton::Plain,
                move || store::open_workspace_run(&id),
            ));
        }
        if held.offers_restart_fresh {
            let id = run_id.clone();
            actions = actions.child(inspector_button(
                "workspace-inspector-restart-fresh",
                "Restart Fresh",
                InspectorButton::Plain,
                move || store::restart_held_run_fresh(&id),
            ));
        }
    }
    if let Some(request) = &inspected.inbox_request {
        let request_id = request.id.clone();
        actions = actions.child(inspector_button(
            "workspace-inspector-review",
            "Review in Inbox",
            InspectorButton::Plain,
            move || store::open_inbox_for_request(&request_id),
        ));
    }
    if inspected.can_stop() {
        actions = actions.child(inspector_button(
            "workspace-inspector-stop",
            "Stop Run",
            InspectorButton::Destructive,
            move || {
                store::stop_workflow_run_by_id(&run_id);
            },
        ));
    }
    actions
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
