//! Machines view: SSH worker fleet master-detail split, schema compatibility pills,
//! catch-up event banners, machine metadata cards, live sessions table, and
//! Update Cores / Add Machine / Machine settings sheets matching `21 Machines.png`.

use factory_machines::{
    MachineCatchUpSummary, MachineConnectionStatus, MachinePlatform, MachineRecord, MachineSession,
    MachinesFleet, NewMachineDraft, SchemaCompatibility, SessionNowTone,
};
use factory_ui_common::controls::{button, detail_tab_with_ref, detail_tabs, form_sheet, input};
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::{icons, long_text::TextInRow, palette};

const MACHINE_LIST_WIDTH: f32 = 312.0;

/// Header toolbar controls shown on the right when `ActiveView::Machines` is active.
pub fn machines_header_controls() -> impl IntoElement {
    nsh_base::toolbar_group()
        .accessibility_label("Machines")
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            button()
                .test_id("machines-header-update-cores")
                .accessibility_label("Update Cores...")
                .disabled(|| store::machines().is_empty())
                .on_press(|| store::set_machines_update_cores_open(true))
                .h(px(30.0))
                .px(px(11.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .disabled_style(|s| s.opacity(0.4))
                .child(icons::download_tray(palette::text_secondary()))
                .child(
                    text("Update Cores...")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            button()
                .test_id("machines-header-add")
                .accessibility_label("Add Machine...")
                .on_press(|| store::set_machines_add_drawer_open(true))
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(8.0))
                .bg(palette::nav_active_bg())
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .active(|s| s.opacity(0.85))
                .child(icons::plus(palette::nav_active_fg()))
                .child(
                    text("Add Machine...")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        )
}

/// Master-detail Machines canvas: scrollable machine list on the left, selected machine detail on the right.
pub fn machines_view() -> impl IntoElement {
    let successor = element_ref();
    // Escape and backdrop dismissal hide the form. The draft belongs to
    // this page and is only cleared after a successful connection.
    let add = add_machine_form(
        signal(String::new()),
        signal(MachinePlatform::Linux),
        signal(String::new()),
        signal(String::new()),
        signal(None),
    );
    let fleet = computed(store::machines_fleet);
    let settings = computed(|| store::selected_machine().map(|m| (m.id, m.name, m.is_local)));
    view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_row()
        .bg(palette::canvas_bg())
        .child(machine_list_pane())
        .child(machine_detail_pane(successor))
        .child(
            form_sheet(
                "Update Bruk Cores",
                store::machines_update_cores_open,
                || store::set_machines_update_cores_open(false),
            )
            .child(sheet_body(dynamic(move || update_cores_form(&fleet.get())))),
        )
        .child(
            form_sheet("Add SSH Machine", store::machines_add_drawer_open, || {
                store::set_machines_add_drawer_open(false)
            })
            .child(sheet_body(add)),
        )
        .child(
            form_sheet(
                "Machine settings",
                store::machines_settings_open,
                close_settings,
            )
            // Access changes and removal can replace the original trigger.
            .on_close(move || successor.focus())
            .child(sheet_body(dynamic(move || {
                settings
                    .get()
                    .map(|(id, name, local)| machine_settings_form(id, name, local))
            }))),
        )
}

fn close_settings() {
    if store::machines_settings_open() {
        store::toggle_machines_settings_open();
    }
}

fn sheet_body(content: impl IntoElement) -> impl IntoElement {
    scroll()
        .flex_1()
        .min_h(px(0.0))
        .child(view().p(px(20.0)).child(content))
}

// --- Left Machine List Pane -------------------------------------------------------------

fn machine_list_pane() -> impl IntoElement {
    let fleet = computed(store::machines_fleet);
    let schema = computed(move || fleet.with(|f| f.bruk_schema));
    let selected = computed(store::selected_machine_id);
    let list = view()
        .p(px(14.0))
        .child(when(
            move || fleet.with(|f| f.machines.is_empty()),
            || {
                view()
                    .p(px(14.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::card_bg())
                    .gap(px(4.0))
                    .child(
                        text("No machines yet")
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_primary()),
                    )
                    .child(
                        text("Add a local or remote SSH machine to run workflow sessions.")
                            .text_size(px(12.0))
                            .text_color(palette::text_muted()),
                    )
            },
        ))
        .child(when(
            move || !fleet.with(|f| f.machines.is_empty()),
            move || {
                detail_tabs("Machines").gap(px(10.0)).child(each(
                    move || fleet.with(|f| f.machines.clone()),
                    |machine| machine.id,
                    move |machine, _| machine_tab(machine, selected, schema),
                ))
            },
        ));
    let hint = text(
        "Machines connect over SSH with a key. Sessions keep running on a machine when Bruk disconnects, and catch up when it reconnects. On every connection Bruk and the core compare data schemas; version numbers only matter when the schema differs.",
    )
    .text_size(px(11.5))
    .text_color(palette::text_muted());
    view()
        .test_id("machines-list-pane")
        .w(px(MACHINE_LIST_WIDTH))
        .flex_shrink_0()
        .min_h(px(0.0))
        .bg(palette::canvas_bg())
        .border_r_1()
        .border_color(palette::border_color())
        .child(
            scroll()
                .flex_1()
                .child(list)
                .child(view().px(px(18.0)).pt(px(2.0)).pb(px(24.0)).child(hint)),
        )
}

fn machine_tab(
    machine: ReadSignal<MachineRecord>,
    selected: Memo<Option<u64>>,
    schema: Memo<u32>,
) -> impl IntoElement {
    let id = machine.get_untracked().id;
    let current = computed(move || selected.get() == Some(id));
    let slug = slugify(&machine.get_untracked().name);
    let row = element_ref();
    detail_tab_with_ref(
        move || machine.with(|m| Some(SharedString::from(m.name.clone()))),
        &row,
    )
    .test_id(&format!("machine-card-{slug}"))
    .selected(current)
    .accessibility_description(move || {
        machine.with(|m| {
            let compatibility = m
                .compatibility(schema.get())
                .badge_label()
                .map(|s| format!(", {s}"))
                .unwrap_or_default();
            Some(SharedString::from(format!(
                "{}, {}, {}, {}, core {}, schema {}{}",
                m.status.label(),
                m.status_detail,
                m.session_count_label(),
                m.os_short,
                m.core_version,
                m.core_schema,
                compatibility
            )))
        })
    })
    .on_press(move || {
        if !current.get_untracked() {
            store::select_machine(id);
        }
    })
    .rounded(px(11.0))
    .child(dynamic(move || {
        machine_list_card(&machine.get(), schema.get(), current.get(), row)
    }))
}

fn machine_list_card(
    machine: &MachineRecord,
    bruk_schema: u32,
    is_selected: bool,
    row: ElementRef,
) -> impl IntoElement + use<> {
    let slug = slugify(&machine.name);
    let test_id = format!("machine-card-{slug}");
    let compat = machine.compatibility(bruk_schema);
    let badge_bg = if is_selected {
        palette::machine_badge_selected_bg()
    } else {
        palette::machine_badge_bg()
    };

    let mut content = view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(4.5))
        // A long name is cut with an ellipsis beside the session count, which stays whole.
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(machine.name.clone())
                        .test_id(&format!("{test_id}-name"))
                        .shrink_and_truncate()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(machine.session_count_label())
                        .test_id(&format!("{test_id}-sessions"))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .tabular_nums()
                        .text_color(palette::text_muted()),
                ),
        )
        .child(
            text(machine.os_short.clone())
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
        // A long detail is cut with an ellipsis beside the status, which stays whole.
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .pt(px(2.0))
                .child(status_icon(machine.status))
                .child(
                    text(machine.status.label())
                        .flex_shrink_0()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(status_text_color(machine.status)),
                )
                .child(
                    text(machine.status_detail.clone())
                        .test_id(&format!("{test_id}-status-detail"))
                        .shrink_and_truncate()
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
        // A long core version, such as a prerelease's, is cut with an ellipsis before its schema,
        // which stays whole.
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(
                    text("Core")
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                )
                .child(
                    text(machine.core_version.clone())
                        .test_id(&format!("{test_id}-core-version"))
                        .shrink_and_truncate()
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .tabular_nums()
                        .text_color(palette::text_secondary()),
                )
                .child(
                    text(format!("schema {}", machine.core_schema))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .tabular_nums()
                        .text_color(palette::text_muted()),
                ),
        );

    if let Some(badge) = compat.badge_label() {
        let (bg, border, fg) = match compat {
            SchemaCompatibility::CoreUpdateSuggested => (
                palette::pill_warning_bg(),
                palette::pill_warning_border(),
                palette::pill_warning_text(),
            ),
            SchemaCompatibility::NeedsNewerBruk => (
                palette::pill_error_bg(),
                palette::pill_error_border(),
                palette::pill_error_text(),
            ),
            SchemaCompatibility::InSync => unreachable!(),
        };
        content = content.child(
            view().pt(px(2.0)).flex_row().child(
                view()
                    .px(px(8.0))
                    .py(px(2.5))
                    .rounded_full()
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    .child(
                        text(badge)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg),
                    ),
            ),
        );
    }

    let mut card = view()
        .rounded(px(11.0))
        .px(px(12.0))
        .py(px(11.0))
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .bg(if is_selected {
            palette::card_selected_bg()
        } else {
            palette::card_bg()
        })
        .hover(move |s| {
            if is_selected {
                s
            } else {
                s.bg(palette::card_inset_bg())
            }
        })
        .active(|s| s.opacity(0.9))
        .child(
            view()
                .w(px(28.0))
                .h(px(26.0))
                .mt(px(1.0))
                .rounded(px(6.0))
                .bg(badge_bg)
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(
                    text(machine.platform.short_badge())
                        .app_class("font-mono")
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(content);

    card = if is_selected {
        // A sheet can add or remove a machine. Show its successor once
        // the card is laid out without taking focus away from the sheet.
        card.border_2()
            .border_color(palette::card_selected_border())
            .on_layout(move |_: &Bounds<Points>| {
                row.reveal(
                    nsh_core::RevealOptions::default()
                        .vertical(nsh_core::ScrollAlignment::Nearest)
                        .animated(false),
                );
            })
    } else {
        card.border_1().border_color(palette::border_color())
    };

    card
}

// --- Right Machine Detail Pane ----------------------------------------------------------

fn machine_detail_pane(successor: ElementRef) -> impl IntoElement {
    // Expanding the changes must leave the disclosure button focused.
    let fleet = computed(store::machines_fleet);
    let selected = computed(store::selected_machine);
    scroll()
        .test_id("machines-detail-pane")
        .role(AccessibilityRole::TabPanel)
        .label("Machine details")
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .bg(palette::card_bg())
        .child(dynamic(move || {
            let fleet = fleet.get();
            let selected = selected.get();
            let mut container = view().flex_1().px(px(28.0)).py(px(22.0)).gap(px(18.0));

            if let Some(machine) = selected {
                container = container.child(machine_detail_header(&machine));

                if let Some(banner) =
                    machine_status_banner(&machine, fleet.bruk_schema, &fleet.bruk_version)
                {
                    container = container.child(banner);
                }

                container = container
                    .child(machine_info_cards_row(&machine, fleet.bruk_schema))
                    .child(machine_sessions_section(&machine))
                    .child(machine_footer_row(&machine, successor));
            } else {
                container = container.child(
                    view()
                        .test_id("machines-empty-state")
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .py(px(64.0))
                        .px(px(24.0))
                        .gap(px(12.0))
                        .child(
                            view()
                                .w(px(44.0))
                                .h(px(44.0))
                                .rounded(px(11.0))
                                .bg(palette::subtle_surface_bg())
                                .border_1()
                                .border_color(palette::divider_color())
                                .items_center()
                                .justify_center()
                                .child(icons::machines(palette::text_secondary())),
                        )
                        .child(
                            text("No machines configured")
                                .text_size(px(17.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(
                                "Connect remote Linux, macOS, or Windows hosts over SSH with a key to run and resume workflow sessions across machines.",
                            )
                            .text_center()
                            .w(px(420.0))
                            .text_size(px(13.0))
                            .text_color(palette::text_muted()),
                        )
                        .child(
                            button()
                                .test_id("machines-empty-add").element_ref(&successor)
                                .accessibility_label("Add Machine")
                                .on_press(|| store::set_machines_add_drawer_open(true))
                                .mt(px(4.0))
                                .h(px(34.0))
                                .px(px(15.0))
                                .rounded(px(8.0))
                                .bg(palette::nav_active_bg())
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .active(|s| s.opacity(0.85))
                                .child(icons::plus(palette::nav_active_fg()))
                                .child(
                                    text("Add Machine...")
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette::nav_active_fg()),
                                ),
                        ),
                );
            }

            container
        }))
}

/// The selected machine's name and status, and Open in Terminal and Disconnect or Reconnect. A
/// long name is cut with an ellipsis, so the status pill and the buttons stay whole.
fn machine_detail_header(machine: &MachineRecord) -> impl IntoElement {
    let id = machine.id;
    let (pill_bg, pill_fg) = status_pill_colors(machine.status);

    let mut actions = nsh_base::toolbar()
        .accessibility_label("Machine actions")
        .test_id("machine-detail-actions")
        .flex_shrink_0()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            button()
                .test_id("machine-action-terminal")
                .accessibility_label("Open in Terminal")
                .on_press(move || store::open_machine_in_terminal(id))
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(
                    text("Open in Terminal")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        );

    if !machine.is_local {
        let is_offline = machine.status.is_offline();
        let label = if is_offline {
            "Reconnect"
        } else {
            "Disconnect"
        };
        actions = actions.child(
            button()
                .test_id("machine-action-connection")
                .accessibility_label(label)
                .on_press(move || {
                    if is_offline {
                        store::reconnect_machine(id);
                    } else {
                        store::disconnect_machine(id);
                    }
                })
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(
                    text(label)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        );
    }

    view()
        .test_id("machine-detail-header")
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(
            view()
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    text(machine.name.clone())
                        .test_id("machine-detail-name")
                        .shrink_and_truncate()
                        .text_size(px(21.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    view()
                        .test_id("machine-detail-status")
                        .flex_shrink_0()
                        .px(px(10.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(pill_bg)
                        .child(
                            text(machine.status.label())
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pill_fg),
                        ),
                ),
        )
        .child(actions)
}

fn machine_status_banner(
    machine: &MachineRecord,
    bruk_schema: u32,
    bruk_version: &str,
) -> Option<AnyElement> {
    if let Some(catch_up) = &machine.catch_up {
        return Some(catch_up_banner(catch_up).into_element());
    }

    let id = machine.id;
    let compat = machine.compatibility(bruk_schema);
    if compat == SchemaCompatibility::CoreUpdateSuggested {
        return Some(
            view()
                .rounded(px(10.0))
                .border_1()
                .border_color(palette::pill_warning_border())
                .bg(palette::callout_amber_bg())
                .px(px(14.0))
                .py(px(12.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(14.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_start()
                        .gap(px(10.0))
                        .child(view().pt(px(1.5)).child(icons::alert_circle(palette::pill_warning_text())))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap(px(3.0))
                                .child(
                                    text(format!(
                                        "Core {} (schema {}) is behind Bruk {} (schema {})",
                                        machine.core_version,
                                        machine.core_schema,
                                        bruk_version,
                                        bruk_schema
                                    ))
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::pill_warning_text()),
                                )
                                .child(
                                    text(
                                        "Update the Bruk core binary on this host to match schema 7 so session metadata and catch-up events stay fully compatible.",
                                    )
                                    .text_size(px(12.0))
                                    .text_color(palette::text_secondary()),
                                ),
                        ),
                )
                .child(
                    button()
                        .test_id("machine-banner-update-core")
                        .accessibility_label("Update Core")
                        .on_press(move || store::update_machine_core(id))
                        .h(px(28.0))
                        .px(px(11.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .active(|s| s.opacity(0.8))
                        .child(
                            text("Update Core")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                )
                .into_element(),
        );
    }

    if compat == SchemaCompatibility::NeedsNewerBruk {
        return Some(
            view()
                .rounded(px(10.0))
                .border_1()
                .border_color(palette::pill_error_border())
                .bg(palette::pill_error_bg())
                .px(px(14.0))
                .py(px(12.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(14.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_start()
                        .gap(px(10.0))
                        .child(
                            view()
                                .pt(px(1.5))
                                .child(icons::status_not_syncing(palette::pill_error_text())),
                        )
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap(px(3.0))
                                .child(
                                    text(format!(
                                        "Core {} uses data schema {}, which needs a newer Bruk",
                                        machine.core_version, machine.core_schema
                                    ))
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::pill_error_text()),
                                )
                                .child(
                                    text(format!(
                                        "SSH is connected, but syncing is paused because this Bruk ({bruk_version}) only supports up to schema {bruk_schema}."
                                    ))
                                    .text_size(px(12.0))
                                    .text_color(palette::text_secondary()),
                                ),
                        ),
                )
                .child(
                    button()
                        .test_id("machine-banner-check-bruk-update")
                        .accessibility_label(update_label())
                        .disabled(|| !factory_types::Channel::current().updates_enabled())
                        .on_press(store::check_bruk_update)
                        .h(px(28.0))
                        .px(px(11.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .active(|s| s.opacity(0.8))
                        .child(
                            text(update_label())
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                )
                .into_element(),
        );
    }

    if machine.status == MachineConnectionStatus::Unreachable {
        return Some(
            view()
                .rounded(px(10.0))
                .border_1()
                .border_color(palette::pill_error_border())
                .bg(palette::pill_error_bg())
                .px(px(14.0))
                .py(px(12.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(14.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_start()
                        .gap(px(10.0))
                        .child(
                            view()
                                .pt(px(1.5))
                                .child(icons::status_unreachable(palette::pill_error_text())),
                        )
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap(px(3.0))
                                .child(
                                    text(format!(
                                        "Unable to reach {} over SSH ({})",
                                        machine.name, machine.status_detail
                                    ))
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::pill_error_text()),
                                )
                                .child(
                                    text(format!(
                                        "Connection attempts to {} ({}) timed out. Check that the machine is awake and reachable on your network.",
                                        machine.ssh_target, machine.address_primary
                                    ))
                                    .text_size(px(12.0))
                                    .text_color(palette::text_secondary()),
                                ),
                        ),
                )
                .child(
                    button()
                        .test_id("machine-banner-retry-ssh")
                        .accessibility_label("Test Connection")
                        .on_press(move || store::reconnect_machine(id))
                        .h(px(28.0))
                        .px(px(11.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .active(|s| s.opacity(0.8))
                        .child(
                            text("Test Connection")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                )
                .into_element(),
        );
    }

    None
}

fn catch_up_banner(catch_up: &MachineCatchUpSummary) -> impl IntoElement {
    let changes = catch_up.changes.clone();
    let expanded = computed(store::machines_changes_expanded);
    let label = move || {
        if expanded.get() {
            "Hide Changes"
        } else {
            "Show What Changed"
        }
    };
    nsh_base::collapsible()
        .open(expanded)
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::banner_info_border())
        .bg(palette::intake_banner_bg())
        .px(px(14.0))
        .py(px(12.0))
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(14.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_start()
                        .gap(px(10.0))
                        .child(
                            view()
                                .pt(px(1.5))
                                .child(icons::info_circle(palette::link_blue())),
                        )
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap(px(3.5))
                                .child(
                                    text(catch_up.headline.clone())
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette::link_blue()),
                                )
                                .child(
                                    text(catch_up.summary.clone())
                                        .text_size(px(12.0))
                                        .text_color(palette::text_secondary()),
                                ),
                        ),
                )
                .child(
                    button()
                        .test_id("machine-banner-show-changes")
                        .disabled(changes.is_empty())
                        .expanded(move || Some(expanded.get()))
                        .accessibility_label(move || SharedString::from(label()))
                        .on_press(store::toggle_machines_changes_expanded)
                        .h(px(28.0))
                        .px(px(11.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .active(|s| s.opacity(0.8))
                        .child(
                            text(label)
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                ),
        )
        .content(dynamic(move || {
            let mut details = view()
                .test_id("machine-catch-up-changes")
                .pt(px(8.0))
                .pl(px(25.0))
                .border_t_1()
                .border_color(palette::intake_banner_border())
                .gap(px(4.5));
            // A long change wraps beside its bullet, which stays level with its first line.
            for (index, change) in changes.iter().enumerate() {
                details = details.child(
                    view()
                        .flex_row()
                        .items_start()
                        .gap(px(7.0))
                        .child(
                            view()
                                .w(px(4.5))
                                .h(px(4.5))
                                .mt(px(4.5))
                                .rounded_full()
                                .bg(palette::link_blue())
                                .flex_shrink_0(),
                        )
                        .child(
                            text(change.clone())
                                .test_id(&format!("machine-catch-up-change-{index}"))
                                .shrink_and_wrap()
                                .text_size(px(11.5))
                                .text_color(palette::text_secondary()),
                        ),
                );
            }
            details
        }))
}

fn machine_info_cards_row(machine: &MachineRecord, bruk_schema: u32) -> impl IntoElement {
    let core_note_color = match machine.compatibility(bruk_schema) {
        SchemaCompatibility::InSync => palette::text_muted(),
        SchemaCompatibility::CoreUpdateSuggested => palette::pill_warning_text(),
        SchemaCompatibility::NeedsNewerBruk => palette::pill_error_text(),
    };

    view()
        .flex_row()
        .gap(px(12.0))
        .child(info_metric_card(
            "System",
            &machine.os_detail,
            false,
            &machine.hardware_spec,
            false,
            palette::text_muted(),
        ))
        .child(info_metric_card(
            "Address",
            &machine.address_primary,
            true,
            &machine.address_secondary,
            true,
            palette::text_muted(),
        ))
        .child(info_metric_card(
            "SSH",
            &machine.ssh_target,
            true,
            &machine.ssh_key_fingerprint,
            true,
            palette::text_muted(),
        ))
        .child(info_metric_card(
            "Bruk core",
            &machine.core_summary_label(),
            true,
            &machine.core_sync_note,
            false,
            core_note_color,
        ))
}

fn info_metric_card(
    label: &str,
    primary: &str,
    primary_mono: bool,
    secondary: &str,
    secondary_mono: bool,
    secondary_color: palette::Color,
) -> impl IntoElement {
    let test_id = format!("machine-info-{}", slugify(label));
    let primary_el = metric_value(primary, primary_mono)
        .test_id(&format!("{test_id}-primary"))
        .text_size(px(13.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette::text_primary());
    let secondary_el = metric_value(secondary, secondary_mono)
        .test_id(&format!("{test_id}-secondary"))
        .text_size(px(11.5))
        .text_color(secondary_color);

    view()
        .test_id(&test_id)
        .flex_1()
        .min_w(px(0.0))
        .px(px(14.0))
        .py(px(12.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .gap(px(4.0))
        .child(
            text(label.to_owned())
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
        .child(primary_el)
        .child(secondary_el)
}

/// A value in a metric card. A monospace one, such as an address, an SSH target or a key's
/// fingerprint, has few places to break and its end matters, so it keeps to one line and is cut
/// in its middle when the card is too narrow for it. Other values wrap.
fn metric_value(value: &str, mono: bool) -> Text {
    let value = text(value.to_owned());
    if mono {
        value
            .shrink_and_truncate_middle()
            .app_class("font-mono")
            .tabular_nums()
    } else {
        value.shrink_and_wrap()
    }
}

fn machine_sessions_section(machine: &MachineRecord) -> impl IntoElement {
    let mut header = nsh_base::table_row()
        .items_center()
        .px(px(14.0))
        .py(px(9.0))
        .bg(palette::table_header_bg())
        .border_b_1()
        .border_color(palette::divider_color());
    for (title, width) in [
        ("Run", 64.),
        ("Project › workflow", 210.),
        ("Now", 188.),
        ("Link", 116.),
    ] {
        header = header.child(
            nsh_base::table_head()
                .basis(px(width))
                .flex_grow(1.)
                .min_w(px(0.))
                .child(
                    text(title)
                        .shrink_and_truncate()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_muted()),
                ),
        );
    }
    header = header.child(
        nsh_base::table_head().w(px(52.)).flex_shrink_0().child(
            text("Action")
                .text_right()
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        ),
    );
    let mut body = nsh_base::table_body();
    if machine.sessions.is_empty() {
        body = body.child(
            nsh_base::table_row().child(
                nsh_base::table_cell().px(px(14.)).py(px(18.)).child(
                    text(format!("No active sessions on {}.", machine.name))
                        .text_size(px(12.5))
                        .text_color(palette::text_muted()),
                ),
            ),
        );
    } else {
        for (idx, session) in machine.sessions.iter().enumerate() {
            body = body.child(session_table_row(session, idx > 0));
        }
    }
    let table = nsh_base::table()
        .accessibility_label(format!("Sessions on {}", machine.name))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(nsh_base::table_header().child(header))
        .child(body);

    view()
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .items_baseline()
                .gap(px(8.0))
                .child(
                    text("Sessions")
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(machine.sessions_subtitle.clone())
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(table)
}

fn session_table_row(session: &MachineSession, top_divider: bool) -> impl IntoElement {
    let run_number = session.run_number;
    let project_name = session.project_name.clone();
    let workflow_name = session.workflow_name.clone();
    let test_id = format!("machine-session-open-{run_number}");

    let now_color = match session.now_tone {
        SessionNowTone::Attention => palette::workflow_now_amber(),
        SessionNowTone::Active => palette::link_blue(),
        SessionNowTone::Error => palette::destructive_text(),
        SessionNowTone::Muted => palette::text_muted(),
    };

    let mut row = nsh_base::table_row()
        .items_center()
        .px(px(14.0))
        .py(px(10.5))
        .bg(palette::card_bg());

    if top_divider {
        row = row.border_t_1().border_color(palette::divider_color());
    }
    let column = |width| {
        nsh_base::table_cell()
            .basis(px(width))
            .flex_grow(1.)
            .min_w(px(0.))
    };
    row.child(
        column(64.).child(
            text(session.run_tag())
                .label(format!("Run {run_number}"))
                .shrink_and_truncate()
                .app_class("font-mono")
                .text_size(px(12.0))
                .tabular_nums()
                .text_color(palette::text_muted()),
        ),
    )
    .child(
        column(210.).child(
            text(session.project_workflow_label())
                .label(format!(
                    "Run {run_number}, project {project_name}, workflow {workflow_name}"
                ))
                .shrink_and_wrap()
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        ),
    )
    .child(
        column(188.).child(
            text(session.now_label.clone())
                .label(format!("Run {run_number}, now {}", session.now_label))
                .shrink_and_wrap()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(now_color),
        ),
    )
    .child(
        column(116.).child(
            text(session.link_label.clone())
                .label(format!("Run {run_number}, link {}", session.link_label))
                .shrink_and_wrap()
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        ),
    )
    .child(
        nsh_base::table_cell()
            .w(px(52.0))
            .flex_shrink_0()
            .flex_row()
            .justify_end()
            .child(
                button()
                    .test_id(&test_id)
                    .accessibility_label(format!(
                        "Open run #{} {} {}",
                        run_number, project_name, workflow_name
                    ))
                    .on_press(move || {
                        store::open_machine_session(&project_name, &workflow_name, run_number);
                    })
                    .hover(|s| s.opacity(0.75))
                    .active(|s| s.opacity(0.6))
                    .child(
                        view()
                            .border_b_1()
                            .border_color(palette::link_blue())
                            .child(
                                text("Open")
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::link_blue()),
                            ),
                    ),
            ),
    )
}

/// Machine settings, and the projects that can run on the machine beside it. A long list of
/// projects wraps, and the button stays whole and level with its first line.
fn machine_footer_row(machine: &MachineRecord, successor: ElementRef) -> impl IntoElement {
    view()
        .test_id("machine-footer")
        .flex_row()
        .items_start()
        .gap(px(12.0))
        .child(
            button()
                .test_id("machine-settings-toggle")
                .element_ref(&successor)
                .flex_shrink_0()
                .accessibility_label("Machine settings...")
                .on_press(store::toggle_machines_settings_open)
                .hover(|s| s.opacity(0.75))
                .active(|s| s.opacity(0.6))
                .child(
                    view()
                        .border_b_1()
                        .border_color(palette::link_blue())
                        .child(
                            text("Machine settings...")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::link_blue()),
                        ),
                ),
        )
        .child(
            text(format!(
                "Projects that can run here: {}",
                machine.allowed_projects_summary()
            ))
            .test_id("machine-footer-projects")
            .shrink_and_wrap()
            .text_size(px(12.0))
            .text_color(palette::text_muted()),
        )
}

// --- Machine Sheets ---------------------------------------------------------------------

fn update_cores_form(fleet: &MachinesFleet) -> impl IntoElement + use<> {
    let outdated: Vec<&MachineRecord> = fleet
        .machines
        .iter()
        .filter(|m| m.compatibility(fleet.bruk_schema) == SchemaCompatibility::CoreUpdateSuggested)
        .collect();
    let newer: Vec<&MachineRecord> = fleet
        .machines
        .iter()
        .filter(|m| m.compatibility(fleet.bruk_schema) == SchemaCompatibility::NeedsNewerBruk)
        .collect();

    let mut card = view()
        .rounded(px(11.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .p(px(14.0))
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    view()
                        .gap(px(2.0))
                        .child(
                            text("Update Bruk Cores")
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(format!(
                                "Target binary: Bruk core {} (data schema {})",
                                fleet.bruk_version, fleet.bruk_schema
                            ))
                            .text_size(px(11.5))
                            .text_color(palette::text_muted()),
                        ),
                )
                .child(
                    button()
                        .test_id("machines-update-cores-close")
                        .accessibility_label("Close Update Cores")
                        .on_press(|| store::set_machines_update_cores_open(false))
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded(px(6.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(icons::close_x(palette::text_muted())),
                ),
        );

    if outdated.is_empty() {
        card = card.child(
            text("All reachable machines are already running schema 7 or newer.")
                .text_size(px(12.0))
                .text_color(palette::success_text()),
        );
    } else {
        let mut rows = view().gap(px(8.0));
        for machine in &outdated {
            let id = machine.id;
            let slug = slugify(&machine.name);
            // A long name is cut with an ellipsis beside Update, which stays whole.
            rows = rows.child(
                view()
                    .test_id(&format!("machines-update-core-row-{slug}"))
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::card_bg())
                    .child(
                        view()
                            .flex_shrink(1.0)
                            .min_w(px(0.0))
                            .gap(px(2.0))
                            .child(
                                text(machine.name.clone())
                                    .test_id(&format!("machines-update-core-name-{slug}"))
                                    .shrink_and_truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::text_primary()),
                            )
                            .child(
                                text(format!(
                                    "Core {} (schema {}) → {} (schema {})",
                                    machine.core_version,
                                    machine.core_schema,
                                    fleet.bruk_version,
                                    fleet.bruk_schema
                                ))
                                .shrink_and_wrap()
                                .text_size(px(11.5))
                                .text_color(palette::text_muted()),
                            ),
                    )
                    .child(
                        button()
                            .test_id(&format!("machines-update-core-{slug}"))
                            .flex_shrink_0()
                            .accessibility_label(format!("Update core on {}", machine.name))
                            .on_press(move || store::update_machine_core(id))
                            .h(px(26.0))
                            .px(px(10.0))
                            .rounded(px(6.5))
                            .border_1()
                            .border_color(palette::border_color())
                            .bg(palette::control_bg())
                            .items_center()
                            .justify_center()
                            .hover(|s| s.bg(palette::subtle_surface_bg()))
                            .child(
                                text("Update")
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text_primary()),
                            ),
                    ),
            );
        }
        card = card.child(rows).child(
            view().flex_row().justify_end().child(
                button()
                    .test_id("machines-update-all-cores")
                    .accessibility_label("Update All Suggested Cores")
                    .on_press(store::update_all_suggested_cores)
                    .h(px(28.0))
                    .px(px(12.0))
                    .rounded(px(7.0))
                    .bg(palette::nav_active_bg())
                    .items_center()
                    .justify_center()
                    .active(|s| s.opacity(0.85))
                    .child(
                        text("Update All Suggested")
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::nav_active_fg()),
                    ),
            ),
        );
    }

    if !newer.is_empty() {
        let names: Vec<String> = newer.iter().map(|m| m.name.clone()).collect();
        card = card.child(
            text(format!(
                "Skipped (newer schema — update Bruk app instead): {}",
                names.join(", ")
            ))
            .text_size(px(11.5))
            .text_color(palette::text_muted()),
        );
    }

    card
}

// Desktop text inputs handle Escape before the surrounding sheet sees it.
fn machine_input(label: &'static str) -> Input {
    input(label).on_key_press(|key: &str| {
        if key == "Escape" {
            store::set_machines_add_drawer_open(false);
        }
    })
}

fn add_machine_form(
    draft_name: Signal<String>,
    draft_platform: Signal<MachinePlatform>,
    draft_ssh: Signal<String>,
    draft_address: Signal<String>,
    draft_error: Signal<Option<String>>,
) -> impl IntoElement {
    view().test_id("machines-add-form")
        .rounded(px(11.0))
        .border_1()
        .border_color(palette::card_selected_border())
        .bg(palette::card_inset_bg())
        .p(px(14.0))
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    view()
                        .flex_1().min_w(px(0.))
                        .gap(px(2.0))
                        .child(
                            text("Add SSH Machine")
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text("Connect a remote host over SSH with a key and install Bruk core 0.9.0.")
                                .text_size(px(11.5))
                                .text_color(palette::text_muted()),
                        ),
                )
                .child(
                    button()
                        .test_id("machines-add-close")
                        .accessibility_label("Close Add Machine")
                        .on_press(|| store::set_machines_add_drawer_open(false))
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded(px(6.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(icons::close_x(palette::text_muted())),
                ),
        )
        .child(
            view()
                .gap(px(10.0))
                .child(
                    view()
                        .flex_1()
                        .gap(px(4.0))
                        .child(
                            text("Machine name")
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_secondary()),
                        )
                        .child(
                            view()
                                .h(px(30.0))
                                .px(px(9.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .justify_center()
                                .child(
                                    machine_input("Machine name")
                                        .test_id("machines-add-name")
                                        .value(move || draft_name.get())
                                        .on_change(move |v: &str| {
                                            draft_name.set(v.to_owned());
                                            draft_error.set(None);
                                        })
                                        .placeholder("build-box-02")
                                        .bg(AdaptiveColor::TRANSPARENT)
                                        .text_size(px(12.5))
                                        .text_color(palette::text_primary()),
                                ),
                        ),
                )
                .child(
                    view()
                        .flex_1()
                        .gap(px(4.0))
                        .child(
                            text("SSH target")
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_secondary()),
                        )
                        .child(
                            view()
                                .h(px(30.0))
                                .px(px(9.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .justify_center()
                                .child(
                                    machine_input("SSH destination")
                                        .test_id("machines-add-ssh")
                                        .value(move || draft_ssh.get())
                                        .on_change(move |v: &str| {
                                            draft_ssh.set(v.to_owned());
                                            draft_error.set(None);
                                        })
                                        .placeholder("bruk@build-box-02")
                                        .bg(AdaptiveColor::TRANSPARENT)
                                        .text_size(px(12.5))
                                        .text_color(palette::text_primary()),
                                ),
                        ),
                )
                .child(
                    view()
                        .flex_1()
                        .gap(px(4.0))
                        .child(
                            text("Address")
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_secondary()),
                        )
                        .child(
                            view()
                                .h(px(30.0))
                                .px(px(9.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .justify_center()
                                .child(
                                    machine_input("Machine address")
                                        .test_id("machines-add-address")
                                        .value(move || draft_address.get())
                                        .on_change(move |v: &str| {
                                            draft_address.set(v.to_owned());
                                        })
                                        .placeholder("10.0.4.55:22")
                                        .bg(AdaptiveColor::TRANSPARENT)
                                        .text_size(px(12.5))
                                        .text_color(palette::text_primary()),
                                ),
                        ),
                ),
        )
        .child(
            view()
                .items_start()
                .gap(px(14.0))
                .child(
                    nsh_base::radio_group().accessibility_label("Platform")
                        .flex_row().flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            text("Platform")
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_secondary()),
                        )
                        .child(platform_chip(MachinePlatform::Linux, draft_platform))
                        .child(platform_chip(MachinePlatform::Mac, draft_platform))
                        .child(platform_chip(MachinePlatform::Windows, draft_platform)),
                )
                .child(
                    button()
                        .test_id("machines-add-submit")
                        .accessibility_label("Connect Machine")
                        .on_press(move || {
                            let draft = NewMachineDraft {
                                name: draft_name.get(),
                                platform: draft_platform.get(),
                                os_label: String::new(),
                                arch: String::new(),
                                address: draft_address.get(),
                                ssh_target: draft_ssh.get(),
                                allowed_projects: store::available_machine_project_names(),
                            };
                            match store::add_machine(draft) {
                                Ok(()) => {
                                    draft_name.set(String::new());
                                    draft_ssh.set(String::new());
                                    draft_address.set(String::new());
                                    draft_platform.set(MachinePlatform::Linux);
                                    draft_error.set(None);
                                }
                                Err(err) => draft_error.set(Some(err)),
                            }
                        })
                        .h(px(28.0))
                        .px(px(12.0))
                        .rounded(px(7.0))
                        .bg(palette::nav_active_bg())
                        .items_center()
                        .justify_center()
                        .active(|s| s.opacity(0.85))
                        .child(
                            text("Connect Machine")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                ),
        )
        .child(dynamic(move || {
            draft_error.get().map(|err| text(err)
                .test_id("machines-add-error")
                .role(AccessibilityRole::Alert)
                .accessibility_live_region(|| nsh_core::LiveRegion::Assertive)
                .text_size(px(11.5))
                .text_color(palette::destructive_text()))
        }))
}

fn platform_chip(
    platform: MachinePlatform,
    draft_platform: Signal<MachinePlatform>,
) -> impl IntoElement {
    let selected = move || draft_platform.get() == platform;
    nsh_base::radio()
        .checked(selected)
        .focus_visible(factory_ui_common::controls::focus_ring)
        .test_id(&format!("machines-platform-{}", platform.short_badge()))
        .accessibility_label(platform.display_name())
        .on_change(move |_: &bool| draft_platform.set(platform))
        .h(px(26.0))
        .px(px(10.0))
        .rounded(px(6.5))
        .border_1()
        .border_color(move || {
            if selected() {
                palette::card_selected_border()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if selected() {
                palette::card_selected_bg()
            } else {
                palette::control_bg()
            }
        })
        .items_center()
        .justify_center()
        .child(
            text(platform.display_name())
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected() {
                        palette::link_blue()
                    } else {
                        palette::text_secondary()
                    }
                }),
        )
}

fn machine_settings_form(id: u64, name: String, is_local: bool) -> impl IntoElement {
    let available_projects = store::available_machine_project_names();

    // The chips go on to more lines when they don't fit, and a project's name too long for the
    // sheet is cut with an ellipsis.
    let mut chips = view()
        .test_id("machine-settings-projects")
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0));
    if available_projects.is_empty() {
        chips = chips.child(
            text("No registered projects yet.")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    }
    for project in available_projects {
        let project_name = project.clone();
        let allowed = computed(move || {
            store::selected_machine().is_some_and(|machine| {
                machine.id == id && machine.allowed_projects.contains(&project_name)
            })
        });
        let slug = slugify(&project);
        let project_label = project.clone();
        let project_owned = project;
        chips = chips.child(
            factory_ui_common::controls::checkbox(
                move || allowed.get(),
                move || store::toggle_machine_project_access(id, &project_owned),
            )
            .test_id(&format!("machine-setting-project-{slug}"))
            .accessibility_label(project_label.clone())
            .accessibility_hint("Allow this project to run on this machine")
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .h(px(28.0))
            .px(px(10.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(move || {
                if allowed.get() {
                    palette::card_selected_border()
                } else {
                    palette::border_color()
                }
            })
            .bg(move || {
                if allowed.get() {
                    palette::card_selected_bg()
                } else {
                    palette::control_bg()
                }
            })
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .child(
                text(project_label)
                    .shrink_and_truncate()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || {
                        if allowed.get() {
                            palette::link_blue()
                        } else {
                            palette::text_secondary()
                        }
                    }),
            ),
        );
    }

    let mut card = view()
        .test_id("machine-settings-drawer")
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .p(px(14.0))
        .gap(px(10.0))
        // A long name is cut with an ellipsis beside the close button, which stays whole.
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    text(format!("Machine settings · {name}"))
                        .test_id("machine-settings-title")
                        .shrink_and_truncate()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    button()
                        .test_id("machine-settings-close")
                        .accessibility_label("Close Machine Settings")
                        .on_press(close_settings)
                        .flex_shrink_0()
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded(px(6.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(icons::close_x(palette::text_muted())),
                ),
        )
        .child(
            view()
                .gap(px(6.0))
                .child(
                    text("Allowed projects")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                )
                .child(
                    text("Changes to project access take effect immediately.")
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                )
                .child(chips),
        );

    if !is_local {
        card = card.child(
            view()
                .pt(px(8.0))
                .border_t_1()
                .border_color(palette::divider_color())
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("Remove this remote host from Bruk's fleet list.")
                        .shrink_and_wrap()
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                )
                .child(
                    button()
                        .test_id("machine-settings-remove")
                        .accessibility_label("Remove Machine")
                        .flex_shrink_0()
                        .on_press(move || {
                            factory_ui_common::confirmation::confirm_destructive(
                                format!("Remove {name}?"),
                                "Bruk will remove the remote host from this fleet.",
                                "Remove Machine",
                                move || {
                                    if store::selected_machine()
                                        .is_some_and(|m| m.id == id && !m.is_local)
                                    {
                                        store::remove_machine(id);
                                    }
                                },
                            );
                        })
                        .h(px(28.0))
                        .px(px(11.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::pill_error_border())
                        .bg(palette::pill_error_bg())
                        .items_center()
                        .justify_center()
                        .hover(|s| s.opacity(0.85))
                        .child(
                            text("Remove Machine")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::pill_error_text()),
                        ),
                ),
        );
    }

    card
}

// --- Visual Helpers ---------------------------------------------------------------------

fn status_icon(status: MachineConnectionStatus) -> AnyElement {
    let color = status_text_color(status);
    match status {
        MachineConnectionStatus::Connected => icons::status_merged(color).into_element(),
        MachineConnectionStatus::Disconnected => icons::status_disconnected(color).into_element(),
        MachineConnectionStatus::NotSyncing => icons::status_not_syncing(color).into_element(),
        MachineConnectionStatus::Unreachable => icons::status_unreachable(color).into_element(),
    }
}

fn status_text_color(status: MachineConnectionStatus) -> palette::Color {
    match status {
        MachineConnectionStatus::Connected => palette::success_text(),
        MachineConnectionStatus::Disconnected => palette::workflow_now_amber(),
        MachineConnectionStatus::NotSyncing | MachineConnectionStatus::Unreachable => {
            palette::destructive_text()
        }
    }
}

fn status_pill_colors(status: MachineConnectionStatus) -> (palette::Color, palette::Color) {
    match status {
        MachineConnectionStatus::Connected => {
            (palette::status_success_bg(), palette::success_text())
        }
        MachineConnectionStatus::Disconnected => {
            (palette::status_warning_bg(), palette::workflow_now_amber())
        }
        MachineConnectionStatus::NotSyncing | MachineConnectionStatus::Unreachable => {
            (palette::status_error_bg(), palette::destructive_text())
        }
    }
}

fn slugify(value: &str) -> String {
    value
        .to_ascii_lowercase()
        .replace(|c: char| !c.is_ascii_alphanumeric(), "-")
}

fn update_label() -> &'static str {
    if factory_types::Channel::current().updates_enabled() {
        "Check for Bruk Update"
    } else {
        "Rebuild Bruk Dev to Update"
    }
}
