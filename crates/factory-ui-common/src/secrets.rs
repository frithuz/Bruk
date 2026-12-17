//! Secrets management UI: Settings › Secrets tab (App Env secrets, credentials of every kind,
//! command secret managers) and the shared `secret_problem_banner`.

use crate::controls::{button, input};
use factory_config::display_with_tilde;
use factory_secrets::{
    CommandManagerConfig, CredentialKind, ExpiryState, SecretRecord, StoreStatus,
    expiry_date_input, format_expiry_date, has_surrounding_whitespace, local_today,
    parse_expiry_date,
};
use factory_types::{Exposure, SecretProblem, SecretSource, SecretState, Sharing};
use nsh_base::{
    CalendarEntry, CalendarItemKind, DatePickerValue, DateTime, PickedDate, date_picker,
};
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::{icons, long_text::TextInRow, palette};

/// The widest the Secret Storage card's status pill gets. A longer status, such as the OS error
/// that says why the Keychain can't be reached, wraps inside it, and the description beside it
/// keeps the rest of the row.
const STORE_STATUS_MAX_SHARE: f32 = 0.46;

/// A banner for a secret problem (missing secret, locked Keychain, manager auth error, etc.).
/// Red when it stopped a step or turn, amber otherwise.
pub fn secret_problem_banner(problem: SecretProblem, project_name: Option<String>) -> View {
    let blocking = problem.blocking;
    let (bg, border, fg) = if blocking {
        (
            palette::pill_error_bg(),
            palette::pill_error_border(),
            palette::pill_error_text(),
        )
    } else {
        (
            palette::pill_warning_bg(),
            palette::pill_warning_border(),
            palette::pill_warning_text(),
        )
    };
    let heading = if blocking {
        "Secret required — stopped"
    } else {
        "Secret setup"
    };
    let mut row = view()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .px(px(11.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .child(icons::alert_circle(fg))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    text(heading)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg),
                )
                .child(
                    text(problem.title())
                        .selectable(true)
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                ),
        );
    if let Some(label) = problem.fix.button_label() {
        let fix = problem.fix.clone();
        row = row.child(
            button()
                .test_id("secret-problem-fix")
                .accessibility_label(label)
                .on_press(move || store::apply_secret_fix(project_name.as_deref(), &fix))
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
                    text(label)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        );
    }
    row
}

/// Complete Settings › Secrets tab.
pub fn preferences_secrets_tab() -> impl IntoElement {
    let add_app_open = signal(false);
    let draft_name = signal(String::new());
    let draft_value = signal(String::new());
    let draft_reference = signal(String::new());
    let draft_manager = signal("keychain".to_owned());
    let draft_all_projects = signal(true);
    let draft_expiry = signal(String::new());

    let updates = SecretUpdateDrafts::new();

    let add_credential_open = signal(false);
    let draft_credential = CredentialDrafts {
        name: signal(String::new()),
        kind: signal(CredentialKind::GitHubToken),
        value: signal(String::new()),
        expiry: signal(String::new()),
    };

    let add_mgr_open = signal(false);
    let draft_mgr_id = signal(String::new());
    let draft_mgr_name = signal(String::new());
    let draft_mgr_program = signal(String::new());
    let draft_mgr_args = signal(String::new());
    let draft_mgr_timeout = signal("15".to_owned());

    // Apply any Inbox prefill once when opening the tab.
    let (prefill_name, _prefill_scope) = store::take_secrets_prefill();
    if let Some(name) = prefill_name {
        draft_name.set(name);
        add_app_open.set(true);
    }

    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .p(px(22.0))
            .gap(px(18.0))
            .child(dynamic(move || {
                let status = store::secrets_store_status();
                let app_secrets = store::app_env_secrets();
                let credentials = store::credentials();
                let prefs = store::preferences();
                let managers = store::available_secret_managers();
                let path_change = store::db_path_change_pending();

                let mut root = view()
                    .gap(px(16.0))
                    .child(store_status_card(&status, path_change));

                root = root
                    .child(app_env_secrets_card(
                        &app_secrets,
                        &managers,
                        add_app_open,
                        draft_name,
                        draft_value,
                        draft_reference,
                        draft_manager,
                        draft_all_projects,
                        draft_expiry,
                        updates,
                    ))
                    .child(credentials_card(
                        &credentials,
                        add_credential_open,
                        draft_credential,
                        updates,
                    ))
                    .child(secret_managers_card(
                        &prefs.secrets,
                        add_mgr_open,
                        draft_mgr_id,
                        draft_mgr_name,
                        draft_mgr_program,
                        draft_mgr_args,
                        draft_mgr_timeout,
                    ))
                    .child(messages_strip());

                root
            })),
    )
}

fn store_status_card(
    status: &StoreStatus,
    path_change: Option<(std::path::PathBuf, std::path::PathBuf)>,
) -> View {
    let (badge_bg, badge_fg, badge_text) = match status {
        StoreStatus::Available => (
            palette::status_success_bg(),
            palette::success_text(),
            "Keychain available".to_owned(),
        ),
        StoreStatus::Locked => (
            palette::pill_warning_bg(),
            palette::pill_warning_text(),
            "Keychain locked".to_owned(),
        ),
        StoreStatus::Unavailable(msg) => (
            palette::pill_error_bg(),
            palette::pill_error_text(),
            format!("Keychain unavailable: {msg}"),
        ),
    };

    let mut card = grouped_card("Secret Storage").test_id("prefs-secrets-storage-card");
    card = card.child(card_divider()).child(
        view()
            .px(px(16.0))
            .py(px(12.0))
            .gap(px(8.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        view()
                            .test_id("prefs-secrets-storage-description")
                            .flex_1()
                            .min_w(px(0.0))
                            .gap(px(2.0))
                            .child(
                                text("OS-native credential store")
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text_primary()),
                            )
                            .child(
                                text(
                                    "Secret values are stored in your OS Keychain (never in bruk.db or repository files) and redacted from transcripts, diffs, and logs.",
                                )
                                .text_size(px(11.5))
                                .text_color(palette::text_muted()),
                            ),
                    )
                    // A long status, such as the OS error saying why the Keychain can't be
                    // reached, wraps inside the pill, which keeps to its widest, so the
                    // description keeps the rest of the row.
                    .child(
                        view()
                            .test_id("prefs-secrets-store-status-pill")
                            .flex_shrink(1.0)
                            .min_w(px(0.0))
                            .max_w(relative(STORE_STATUS_MAX_SHARE))
                            .px(px(8.5))
                            .py(px(3.0))
                            // As round as a one-line pill's ends, and no rounder once it wraps.
                            .rounded(px(10.0))
                            .bg(badge_bg)
                            .child(
                                text(badge_text)
                                    .test_id("prefs-secrets-store-status")
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(badge_fg),
                            ),
                    ),
            ),
    );

    if cfg!(debug_assertions) && cfg!(target_os = "macos") {
        card = card.child(card_divider()).child(
            view().px(px(16.0)).py(px(9.0)).bg(palette::card_inset_bg()).child(
                text(
                    "Dev build tip: run `task macos:setup-dev-cert` once to sign local dev builds with a stable identity so macOS Keychain does not re-prompt after each rebuild.",
                )
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
            ),
        );
    }

    if let Some((old_path, new_path)) = path_change {
        card = card.child(card_divider()).child(
            view()
                .px(px(16.0))
                .py(px(11.0))
                .gap(px(8.0))
                .bg(palette::pill_warning_bg())
                .child(
                    text(format!(
                        "Database location changed ({} → {}). Confirm whether you moved this database or copied it so Keychain entries stay isolated.",
                        display_with_tilde(&old_path),
                        display_with_tilde(&new_path)
                    ))
                    .text_size(px(12.0))
                    .text_color(palette::text_primary()),
                )
                .child(
                    view()
                        .flex_row()
                        .gap(px(8.0))
                        .child(secondary_button(
                            "prefs-secrets-db-moved",
                            "I Moved the Database",
                            store::confirm_database_moved,
                        ))
                        .child(secondary_button(
                            "prefs-secrets-db-cloned",
                            "This Is a Copy / Clone",
                            store::confirm_database_cloned,
                        )),
                ),
        );
    }

    card
}

#[allow(clippy::too_many_arguments)]
fn app_env_secrets_card(
    secrets: &[SecretRecord],
    managers: &[(String, String)],
    add_open: Signal<bool>,
    draft_name: Signal<String>,
    draft_value: Signal<String>,
    draft_reference: Signal<String>,
    draft_manager: Signal<String>,
    draft_all_projects: Signal<bool>,
    draft_expiry: Signal<String>,
    updates: SecretUpdateDrafts,
) -> View {
    let mut card = grouped_card_with_action(
        "App Environment Secrets",
        "Environment variables for the agent and workflow shell steps of the projects they're shared with. MCP servers' ${VAR}s are filled from them too.",
        secondary_button("prefs-secrets-add-app-btn", "Add Secret", move || {
            store::clear_secrets_messages();
            draft_name.set(String::new());
            draft_value.set(String::new());
            draft_reference.set(String::new());
            draft_manager.set("keychain".to_owned());
            draft_all_projects.set(true);
            draft_expiry.set(String::new());
            add_open.update(|open| *open = !*open);
        }),
    )
    .test_id("prefs-secrets-app-card");

    if secrets.is_empty() {
        card = card.child(card_divider()).child(
            view().px(px(16.0)).py(px(12.0)).child(
                text("No app-level environment secrets configured yet.")
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
            ),
        );
    } else {
        for rec in secrets {
            card = card
                .child(card_divider())
                .child(app_secret_row(rec, updates));
        }
    }

    if add_open.get() {
        let is_keychain = move || draft_manager.get() == "keychain";
        let ws_warning = move || is_keychain() && has_surrounding_whitespace(&draft_value.get());

        let save = move || {
            let name = draft_name.get_untracked();
            let mgr = draft_manager.get_untracked();
            let val = if mgr == "keychain" {
                draft_value
            } else {
                draft_reference
            }
            .get_untracked();
            let expiry = draft_expiry.get_untracked();
            let sharing = if draft_all_projects.get_untracked() {
                Sharing::AllProjects
            } else {
                Sharing::NoProjects
            };
            // Once the Keychain is done, the form may be gone.
            let saved = move || {
                draft_name.try_set(String::new());
                draft_value.try_set(String::new());
                draft_reference.try_set(String::new());
                draft_expiry.try_set(String::new());
                add_open.try_set(false);
            };
            if mgr == "keychain" {
                store::create_app_keychain_secret(&name, &val, sharing, &expiry, saved);
            } else if store::create_app_manager_secret(&name, &mgr, &val, sharing, &expiry) {
                saved();
            }
        };

        // The sources go on to more lines when they don't fit beside "Source:", and a source's
        // name too long for a line of its own is cut with an ellipsis.
        let mut source_picker = nsh_base::radio_group()
            .accessibility_label("Secret source")
            .test_id("prefs-secrets-src-picker")
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                pill_toggle(
                    "prefs-secrets-src-keychain",
                    "Keychain",
                    is_keychain,
                    move || draft_manager.set("keychain".to_owned()),
                )
                .flex_shrink(1.0)
                .min_w(px(0.0)),
            );
        for (mgr_id, mgr_label) in managers {
            let mid = mgr_id.clone();
            let label = mgr_label.clone();
            let id = mid.clone();
            let active = move || draft_manager.get() == id;
            let tid = format!("prefs-secrets-src-{mid}");
            source_picker = source_picker.child(
                pill_toggle(&tid, &label, active, move || {
                    draft_manager.set(mid.clone());
                })
                .flex_shrink(1.0)
                .min_w(px(0.0)),
            );
        }

        // Never unmask a Keychain draft when an arrow changes the source.
        let value_input = dynamic(move || {
            let secure = is_keychain();
            let draft = if secure { draft_value } else { draft_reference };
            input(if secure {
                "Secret value"
            } else {
                "Secret reference"
            })
            .test_id("prefs-secrets-app-value-input")
            .value(move || draft.get())
            .on_change(move |v: &str| draft.set(v.to_owned()))
            .placeholder(if secure {
                "Secret value (masked)"
            } else {
                "Secret reference"
            })
            .masked(secure)
            .app_class("font-mono")
            .flex_1()
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_inset_bg())
            .text_size(px(12.5))
            .text_color(palette::text_primary())
        });

        let mut form = view()
            .test_id("prefs-secrets-app-form")
            .p(px(14.0))
            .gap(px(10.0))
            .bg(palette::card_inset_bg())
            .child(
                view()
                    .test_id("prefs-secrets-src-row")
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        text("Source:")
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .text_color(palette::text_muted()),
                    )
                    .child(source_picker),
            )
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .child(
                        view()
                            .flex_1()
                            .gap(px(4.0))
                            .child(
                                text("Environment variable name")
                                    .text_size(px(11.5))
                                    .text_color(palette::text_muted()),
                            )
                            .child(
                                input("Secret name")
                                    .test_id("prefs-secrets-app-name-input")
                                    .value(move || draft_name.get())
                                    .on_change(move |v: &str| draft_name.set(v.to_owned()))
                                    .placeholder("e.g. LINEAR_API_KEY")
                                    .app_class("font-mono")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(7.0))
                                    .border_1()
                                    .border_color(palette::field_border())
                                    .bg(palette::card_bg())
                                    .text_size(px(12.5))
                                    .text_color(palette::text_primary()),
                            ),
                    )
                    .child(
                        view()
                            .flex_1()
                            .gap(px(4.0))
                            .child(
                                text(move || if is_keychain() { "Value" } else { "Reference" })
                                    .text_size(px(11.5))
                                    .text_color(palette::text_muted()),
                            )
                            .child(value_input),
                    )
                    .child(labelled_expiry_picker(
                        "prefs-secrets-app-expiry",
                        draft_expiry,
                    )),
            );

        form = form.child(when(ws_warning, move || {
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(palette::pill_warning_bg())
                .child(
                    text("Value has leading or trailing whitespace.")
                        .text_size(px(11.5))
                        .text_color(palette::pill_warning_text()),
                )
                .child(secondary_button(
                    "prefs-secrets-trim-ws",
                    "Trim whitespace",
                    move || draft_value.update(|v| *v = v.trim().to_owned()),
                ))
        }));

        form = form
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        text("The agent and workflow shell steps get it, and can read it.")
                            .text_size(px(11.5))
                            .text_color(palette::text_muted()),
                    )
                    .child(
                        nsh_base::radio_group()
                            .accessibility_label("Share with")
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                text("Share:")
                                    .text_size(px(11.5))
                                    .text_color(palette::text_muted()),
                            )
                            .child(pill_toggle(
                                "prefs-secrets-share-all",
                                "All projects",
                                move || draft_all_projects.get(),
                                move || draft_all_projects.set(true),
                            ))
                            .child(pill_toggle(
                                "prefs-secrets-share-none",
                                "No projects",
                                move || !draft_all_projects.get(),
                                move || draft_all_projects.set(false),
                            )),
                    ),
            )
            .child(
                view()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(secondary_button(
                        "prefs-secrets-app-cancel",
                        "Cancel",
                        move || {
                            draft_name.set(String::new());
                            draft_value.set(String::new());
                            draft_reference.set(String::new());
                            draft_expiry.set(String::new());
                            add_open.set(false);
                        },
                    ))
                    .child(primary_button(
                        "prefs-secrets-app-save",
                        "Save Secret",
                        save,
                    )),
            );

        card = card.child(card_divider()).child(form);
    }

    card
}

fn app_secret_row(rec: &SecretRecord, updates: SecretUpdateDrafts) -> View {
    let id = rec.id.clone();
    let id_delete = id.clone();
    let id_switch = id.clone();
    let id_share = id.clone();
    let is_updating = updates.is_open_for(&id);
    let (sharing, exposure) = match &rec.kind {
        factory_types::SecretKind::Env {
            scope: factory_types::EnvScope::App { shared_with },
            exposure,
        } => (shared_with.clone(), *exposure),
        _ => (Sharing::AllProjects, Exposure::default()),
    };
    let broad_warning = matches!(sharing, Sharing::AllProjects) && exposure.is_delivered();
    let value_label = match &rec.source {
        SecretSource::Keychain => {
            if rec.state == SecretState::NeedsValue {
                "Needs value".to_owned()
            } else {
                rec.preview.clone().unwrap_or_else(|| "••••••••".to_owned())
            }
        }
        SecretSource::Manager { reference, .. } => reference.clone(),
    };

    // The heading goes on to more lines where it doesn't fit beside the buttons, and a name or a
    // reference too long for a line of its own is cut in its middle, so its start and its end
    // both show. The source's badge and the expiry date stay whole.
    let mut heading = view()
        .test_id(&format!("prefs-secret-heading-{}", rec.name))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x(px(6.0))
        .gap_y(px(3.0))
        .child(
            text(rec.name.clone())
                .test_id(&format!("prefs-secret-name-{}", rec.name))
                .shrink_and_truncate_middle()
                .app_class("font-mono")
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(source_badge(&rec.source.badge_label()))
        .child(
            text(value_label)
                .test_id(&format!("prefs-secret-value-{}", rec.name))
                .shrink_and_truncate_middle()
                .app_class("font-mono")
                .text_size(px(11.5))
                .text_color(if rec.state == SecretState::NeedsValue {
                    palette::destructive_text()
                } else {
                    palette::text_muted()
                }),
        );
    if let Some(note) = expiry_note(rec) {
        heading = heading.child(note.test_id(&format!("prefs-secret-expiry-{}", rec.name)));
    }
    // Who gets it wraps, and the broad exposure warning goes on to a line of its own where it
    // doesn't fit beside it.
    let mut sharing_line = view()
        .test_id(&format!("prefs-secret-sharing-line-{}", rec.name))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x(px(8.0))
        .gap_y(px(3.0))
        .child(
            text(format!("{} · {}", sharing.label(), exposure.label()))
                .test_id(&format!("prefs-secret-sharing-{}", rec.name))
                .shrink_and_wrap()
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        );
    if broad_warning {
        sharing_line = sharing_line.child(
            view()
                .test_id(&format!("prefs-secret-broad-exposure-{}", rec.name))
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .px(px(6.0))
                .py(px(1.5))
                .rounded(px(4.0))
                .bg(palette::pill_warning_bg())
                .child(
                    text("Broad exposure: every project's agents & shell steps")
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::pill_warning_text()),
                ),
        );
    }
    let mut left = view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(3.0))
        .child(heading)
        .child(sharing_line);

    if !exposure.is_delivered() {
        left = left.child(not_delivered_note());
    }

    let next_sharing = match sharing {
        Sharing::AllProjects => Sharing::NoProjects,
        _ => Sharing::AllProjects,
    };

    let mut actions = view()
        .test_id(&format!("prefs-secret-actions-{}", rec.name))
        .flex_shrink_0()
        .flex_row()
        .items_center()
        .gap(px(6.0));
    if !exposure.is_delivered() {
        actions = actions.child(small_action_button(
            &format!("prefs-secret-deliver-{}", rec.name),
            "Switch to Agent and Steps",
            move || store::switch_secret_to_agent_and_steps(&id_switch),
        ));
    }
    actions = actions.child(small_action_button(
        &format!("prefs-secret-share-{}", rec.name),
        match sharing {
            Sharing::AllProjects => "All Projects",
            _ => "No Projects",
        },
        move || store::update_app_secret_sharing(&id_share, next_sharing.clone()),
    ));

    actions = actions.child(update_secret_button(
        &format!("prefs-secret-update-{}", rec.name),
        rec,
        updates,
    ));

    actions = actions.child(
        button()
            .test_id(&format!("prefs-secret-delete-{}", rec.name))
            .on_press(move || store::delete_secret_by_id(&id_delete))
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(5.0))
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .child(
                text("Delete")
                    .text_size(px(11.5))
                    .text_color(palette::destructive_text()),
            ),
    );

    let mut row = view().px(px(16.0)).py(px(10.0)).gap(px(8.0)).child(
        view()
            .test_id(&format!("prefs-secret-row-{}", rec.name))
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(left)
            .child(actions),
    );

    if is_updating {
        row = row.child(update_secret_form(
            "prefs-secret-update",
            rec,
            updates,
            None,
        ));
    }

    row
}

/// Says why a secret saved as "MCP servers only" no longer reaches anything, and what to do.
pub fn not_delivered_note() -> View {
    view()
        .px(px(6.0))
        .py(px(3.0))
        .rounded(px(4.0))
        .bg(palette::pill_warning_bg())
        .child(
            text(
                "Saved as \"MCP servers only\", which Bruk no longer delivers, so nothing gets this \
                 secret. If an MCP server needs it, sign that server in through the agent instead, \
                 or switch the secret to \"Agent and steps\", which also makes it visible to the \
                 agent.",
            )
            .text_size(px(10.5))
            .text_color(palette::pill_warning_text()),
        )
}

/// What the Credentials card's add form holds.
#[derive(Clone, Copy)]
struct CredentialDrafts {
    name: Signal<String>,
    kind: Signal<CredentialKind>,
    value: Signal<String>,
    expiry: Signal<String>,
}

impl CredentialDrafts {
    /// Empties the form; once a save is done, the form may be gone.
    fn clear(self) {
        self.name.try_set(String::new());
        self.kind.try_set(CredentialKind::GitHubToken);
        self.value.try_set(String::new());
        self.expiry.try_set(String::new());
    }
}

/// The credentials that never reach an agent or a shell step, of every kind: GitHub tokens a
/// project can sign in with, API keys and others that modules' secret pickers offer by kind.
fn credentials_card(
    credentials: &[SecretRecord],
    add_open: Signal<bool>,
    drafts: CredentialDrafts,
    updates: SecretUpdateDrafts,
) -> View {
    let mut card = grouped_card_with_action(
        "Credentials",
        "Sealed credentials Bruk reads by id: for a project's GitHub sign-in, or for the modules you pick them for. They never reach an agent or a shell step.",
        secondary_button(
            "prefs-secrets-add-credential-btn",
            "Add Credential",
            move || {
                store::clear_secrets_messages();
                drafts.clear();
                add_open.update(|open| *open = !*open);
            },
        ),
    )
    .test_id("prefs-secrets-credentials-card");

    if credentials.is_empty() {
        card = card.child(card_divider()).child(
            view().px(px(16.0)).py(px(10.0)).child(
                text("No credentials saved yet.")
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
            ),
        );
    }
    for credential in credentials {
        card = card
            .child(card_divider())
            .child(credential_row(credential, updates));
    }

    if add_open.get() {
        card = card
            .child(card_divider())
            .child(add_credential_form(add_open, drafts));
    }

    card
}

/// One credential: its name, kind, preview and expiry date, who signs in with it (a GitHub
/// token), and **Update…** and Delete.
fn credential_row(credential: &SecretRecord, updates: SecretUpdateDrafts) -> View {
    let id = credential.id.clone();
    let kind = credential
        .credential_kind()
        .unwrap_or(CredentialKind::Other);
    // The heading goes on to more lines where it doesn't fit beside the buttons. A name too long
    // for a line of its own is cut with an ellipsis, and a reference in its middle, so its start
    // and its end both show. The kind's badge and the expiry date stay whole.
    let mut heading = view()
        .test_id(&format!("prefs-credential-heading-{}", credential.name))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x(px(6.0))
        .gap_y(px(3.0))
        .child(
            text(credential.name.clone())
                .test_id(&format!("prefs-credential-name-{}", credential.name))
                .shrink_and_truncate()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
        .child(source_badge(kind.label()))
        .child(
            text(credential.display_preview())
                .test_id(&format!("prefs-credential-value-{}", credential.name))
                .shrink_and_truncate_middle()
                .app_class("font-mono")
                .text_size(px(11.5))
                .text_color(if credential.state == SecretState::NeedsValue {
                    palette::destructive_text()
                } else {
                    palette::text_muted()
                }),
        );
    if let Some(note) = expiry_note(credential) {
        heading =
            heading.child(note.test_id(&format!("prefs-credential-expiry-{}", credential.name)));
    }
    let mut left = view().flex_1().min_w(px(0.0)).gap(px(2.0)).child(heading);
    if kind == CredentialKind::GitHubToken {
        let projects = store::projects_using_github_token(&id);
        left = left.child(
            text(if projects.is_empty() {
                "No project signs in with it yet".to_owned()
            } else {
                format!("Used by: {}", projects.join(", "))
            })
            .text_size(px(11.0))
            .text_color(palette::text_muted()),
        );
    }
    let delete_id = id.clone();
    let mut row = view().px(px(16.0)).py(px(10.0)).gap(px(8.0)).child(
        view()
            .test_id(&format!("prefs-credential-row-{}", credential.name))
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(left)
            .child(
                view()
                    .test_id(&format!("prefs-credential-actions-{}", credential.name))
                    .flex_shrink_0()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(update_secret_button(
                        &format!("prefs-credential-update-{}", credential.name),
                        credential,
                        updates,
                    ))
                    .child(
                        button()
                            .test_id(&format!("prefs-credential-delete-{}", credential.name))
                            .on_press(move || store::delete_secret_by_id(&delete_id))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .hover(|s| s.bg(palette::subtle_surface_bg()))
                            .child(
                                text("Delete")
                                    .text_size(px(11.5))
                                    .text_color(palette::destructive_text()),
                            ),
                    ),
            ),
    );
    if updates.is_open_for(&id) {
        row = row.child(update_secret_form(
            "prefs-credential-update",
            credential,
            updates,
            None,
        ));
    }
    row
}

/// **Add Credential**'s form: a name, a kind, the value (masked) and an optional expiry date.
fn add_credential_form(add_open: Signal<bool>, drafts: CredentialDrafts) -> View {
    let mut kinds = nsh_base::radio_group()
        .accessibility_label("Credential kind")
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
            text("Kind:")
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    for choice in CredentialKind::ALL {
        kinds = kinds.child(pill_toggle(
            &format!("prefs-secrets-credential-kind-{}", choice.id()),
            choice.label(),
            move || drafts.kind.get() == choice,
            move || drafts.kind.set(choice),
        ));
    }
    let field = |label: &'static str, field: View| {
        view()
            .flex_1()
            .gap(px(4.0))
            .child(
                text(label)
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            )
            .child(field)
    };
    view()
        .p(px(14.0))
        .gap(px(10.0))
        .bg(palette::card_inset_bg())
        .child(kinds)
        .child(
            view()
                .flex_row()
                .gap(px(10.0))
                .child(field(
                    "Name",
                    view().child(
                        input("Credential name")
                            .test_id("prefs-secrets-credential-name-input")
                            .value(move || drafts.name.get())
                            .on_change(move |v: &str| drafts.name.set(v.to_owned()))
                            .placeholder(move || match drafts.kind.get() {
                                CredentialKind::GitHubToken => "e.g. Work GitHub",
                                CredentialKind::ApiKey => "e.g. It's a Plan",
                                CredentialKind::Other => "e.g. Webhook signing secret",
                            })
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(palette::border_color())
                            .bg(palette::card_bg())
                            .text_size(px(12.5))
                            .text_color(palette::text_primary()),
                    ),
                ))
                .child(field(
                    "Value",
                    view().child(
                        input("Credential value")
                            .test_id("prefs-secrets-credential-value-input")
                            .masked(true)
                            .value(move || drafts.value.get())
                            .on_change(move |v: &str| drafts.value.set(v.to_owned()))
                            .placeholder(move || match drafts.kind.get() {
                                CredentialKind::GitHubToken => "ghp_...",
                                CredentialKind::ApiKey => "API key (masked)",
                                CredentialKind::Other => "Value (masked)",
                            })
                            .app_class("font-mono")
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(palette::border_color())
                            .bg(palette::card_bg())
                            .text_size(px(12.5))
                            .text_color(palette::text_primary()),
                    ),
                ))
                .child(labelled_expiry_picker(
                    "prefs-secrets-credential-expiry",
                    drafts.expiry,
                )),
        )
        .child(
            view()
                .flex_row()
                .justify_end()
                .gap(px(8.0))
                .child(secondary_button(
                    "prefs-secrets-credential-cancel",
                    "Cancel",
                    move || {
                        drafts.clear();
                        add_open.set(false);
                    },
                ))
                .child(primary_button(
                    "prefs-secrets-credential-save",
                    "Save Credential",
                    move || {
                        store::create_credential(
                            &drafts.name.get_untracked(),
                            drafts.kind.get_untracked(),
                            &drafts.value.get_untracked(),
                            &drafts.expiry.get_untracked(),
                            move || {
                                drafts.clear();
                                add_open.try_set(false);
                            },
                        );
                    },
                )),
        )
}

fn secret_managers_card(
    settings: &factory_secrets::SecretsSettings,
    add_mgr_open: Signal<bool>,
    draft_mgr_id: Signal<String>,
    draft_mgr_name: Signal<String>,
    draft_mgr_program: Signal<String>,
    draft_mgr_args: Signal<String>,
    draft_mgr_timeout: Signal<String>,
) -> View {
    let mut card = grouped_card_with_action(
        "Secret Managers",
        "Resolve secret references on demand from command-line secret managers.",
        secondary_button(
            "prefs-secrets-add-mgr-btn",
            "Add Command Manager",
            move || {
                store::clear_secrets_messages();
                draft_mgr_id.set(String::new());
                draft_mgr_name.set(String::new());
                draft_mgr_program.set(String::new());
                draft_mgr_args.set(String::new());
                draft_mgr_timeout.set("15".to_owned());
                add_mgr_open.update(|open| *open = !*open);
            },
        ),
    )
    .test_id("prefs-secrets-managers-card");

    if settings.command_managers.is_empty() {
        card = card.child(card_divider()).child(
            view().px(px(16.0)).py(px(10.0)).child(
                text("No command managers configured yet.")
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
            ),
        );
    }

    // Configured Command Managers. A long name or command wraps in the room Remove leaves it, and
    // Remove stays whole.
    for mgr in &settings.command_managers {
        let mid = mgr.id.clone();
        card = card.child(card_divider()).child(
            view()
                .test_id(&format!("prefs-secrets-mgr-row-{}", mgr.id))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(16.0))
                .py(px(10.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(2.0))
                        .child(
                            text(format!("{} ({})", mgr.name, mgr.id))
                                .test_id(&format!("prefs-secrets-mgr-name-{}", mgr.id))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(format!("{} {}", mgr.program, mgr.args.join(" ")))
                                .test_id(&format!("prefs-secrets-mgr-command-{}", mgr.id))
                                .app_class("font-mono")
                                .text_size(px(11.0))
                                .text_color(palette::text_muted()),
                        ),
                )
                .child(
                    button()
                        .test_id(&format!("prefs-secrets-mgr-remove-{}", mgr.id))
                        .on_press(move || store::remove_command_manager(&mid))
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(
                            text("Remove")
                                .text_size(px(11.5))
                                .text_color(palette::destructive_text()),
                        ),
                ),
        );
    }

    if add_mgr_open.get() {
        let apply_preset = move |preset: factory_secrets::CommandManagerPreset| {
            let cfg = preset.to_config(preset.id.to_owned());
            draft_mgr_id.set(cfg.id);
            draft_mgr_name.set(cfg.name);
            draft_mgr_program.set(cfg.program);
            draft_mgr_args.set(cfg.args.join("\n"));
            draft_mgr_timeout.set(cfg.timeout_secs.to_string());
        };
        let mut presets_row = view().flex_row().items_center().gap(px(6.0)).child(
            text("Presets:")
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
        for preset in factory_secrets::BUILT_IN_COMMAND_MANAGER_PRESETS {
            let p = *preset;
            let tid = format!("prefs-mgr-preset-{}", p.id);
            presets_row = presets_row.child(small_action_button(&tid, p.id, move || {
                apply_preset(p);
            }));
        }
        card = card.child(card_divider()).child(
            view()
                .p(px(14.0))
                .gap(px(8.0))
                .bg(palette::card_inset_bg())
                .child(presets_row)
                .child(
                    view()
                        .flex_row()
                        .gap(px(8.0))
                        .child(
                            input("Secret manager ID")
                                .test_id("prefs-secrets-mgr-id")
                                .flex_1()
                                .value(move || draft_mgr_id.get())
                                .on_change(move |v: &str| draft_mgr_id.set(v.to_owned()))
                                .placeholder("ID (e.g. bws)")
                                .app_class("font-mono")
                                .px(px(9.0))
                                .py(px(5.5))
                                .rounded(px(6.5))
                                .border_1()
                                .border_color(palette::field_border())
                                .bg(palette::card_bg())
                                .text_size(px(12.0))
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            input("Secret manager display name")
                                .test_id("prefs-secrets-mgr-name")
                                .flex_1()
                                .value(move || draft_mgr_name.get())
                                .on_change(move |v: &str| draft_mgr_name.set(v.to_owned()))
                                .placeholder("Display name")
                                .px(px(9.0))
                                .py(px(5.5))
                                .rounded(px(6.5))
                                .border_1()
                                .border_color(palette::field_border())
                                .bg(palette::card_bg())
                                .text_size(px(12.0))
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .gap(px(8.0))
                        .child(
                            input("Secret manager program")
                                .test_id("prefs-secrets-mgr-program")
                                .flex_1()
                                .value(move || draft_mgr_program.get())
                                .on_change(move |v: &str| draft_mgr_program.set(v.to_owned()))
                                .placeholder("Program (e.g. bws or /opt/homebrew/bin/vault)")
                                .app_class("font-mono")
                                .px(px(9.0))
                                .py(px(5.5))
                                .rounded(px(6.5))
                                .border_1()
                                .border_color(palette::field_border())
                                .bg(palette::card_bg())
                                .text_size(px(12.0))
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            input("Secret manager timeout")
                                .test_id("prefs-secrets-mgr-timeout")
                                .w(px(84.0))
                                .value(move || draft_mgr_timeout.get())
                                .on_change(move |v: &str| draft_mgr_timeout.set(v.to_owned()))
                                .placeholder("15s")
                                .app_class("font-mono")
                                .px(px(9.0))
                                .py(px(5.5))
                                .rounded(px(6.5))
                                .border_1()
                                .border_color(palette::field_border())
                                .bg(palette::card_bg())
                                .text_size(px(12.0))
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    input("Secret manager arguments")
                        .test_id("prefs-secrets-mgr-args")
                        .multiline(true)
                        .h(px(64.0))
                        .value(move || draft_mgr_args.get())
                        .on_change(move |v: &str| draft_mgr_args.set(v.to_owned()))
                        .placeholder("One argument per line (use {ref} for the secret reference)")
                        .app_class("font-mono")
                        .px(px(9.0))
                        .py(px(5.5))
                        .rounded(px(6.5))
                        .border_1()
                        .border_color(palette::field_border())
                        .bg(palette::card_bg())
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                )
                .child(
                    view()
                        .flex_row()
                        .justify_end()
                        .gap(px(8.0))
                        .child(secondary_button(
                            "prefs-secrets-mgr-cancel",
                            "Cancel",
                            move || {
                                add_mgr_open.set(false);
                            },
                        ))
                        .child(primary_button(
                            "prefs-secrets-mgr-save",
                            "Save Manager",
                            move || {
                                let args: Vec<String> = draft_mgr_args
                                    .get_untracked()
                                    .lines()
                                    .map(str::trim)
                                    .filter(|l| !l.is_empty())
                                    .map(str::to_owned)
                                    .collect();
                                let timeout = draft_mgr_timeout
                                    .get_untracked()
                                    .trim()
                                    .parse::<u64>()
                                    .unwrap_or(15)
                                    .clamp(1, 120);
                                let cfg = CommandManagerConfig {
                                    id: draft_mgr_id.get_untracked().trim().to_owned(),
                                    name: draft_mgr_name.get_untracked().trim().to_owned(),
                                    enabled: true,
                                    program: draft_mgr_program.get_untracked().trim().to_owned(),
                                    args,
                                    auth_env: Default::default(),
                                    timeout_secs: timeout,
                                    not_found_pattern: None,
                                };
                                if store::upsert_command_manager(cfg) {
                                    add_mgr_open.set(false);
                                }
                            },
                        )),
                ),
        );
    }

    card
}

/// What a secret's update form edits: the secret it's open for, and the value and expiry date
/// typed in it. One per page, so one form is open at a time.
#[derive(Clone, Copy)]
pub struct SecretUpdateDrafts {
    editing: Signal<Option<String>>,
    value: Signal<String>,
    expiry: Signal<String>,
}

impl SecretUpdateDrafts {
    /// No form open.
    pub fn new() -> Self {
        Self {
            editing: signal(None),
            value: signal(String::new()),
            expiry: signal(String::new()),
        }
    }

    /// Opens the form for `record`: the value empty, since Bruk never shows it, and the expiry
    /// date as it is.
    pub fn open(self, record: &SecretRecord) {
        self.value.set(String::new());
        self.expiry.set(expiry_date_input(record.expires_on));
        self.editing.set(Some(record.id.clone()));
    }

    /// Whether the form is open for the secret `id`.
    pub fn is_open_for(self, id: &str) -> bool {
        self.editing.get().as_deref() == Some(id)
    }

    /// Closes the form, forgetting what was typed; once a save is done, the form may be gone.
    fn close(self) {
        self.value.try_set(String::new());
        self.expiry.try_set(String::new());
        self.editing.try_set(None);
    }
}

impl Default for SecretUpdateDrafts {
    fn default() -> Self {
        Self::new()
    }
}

/// The **Update…** action every secret has wherever it's listed: it opens the secret's update
/// form.
pub fn update_secret_button(
    test_id: &str,
    record: &SecretRecord,
    drafts: SecretUpdateDrafts,
) -> View {
    let record = record.clone();
    view().child(small_action_button(test_id, "Update\u{2026}", move || {
        drafts.open(&record)
    }))
}

/// A secret's update form, its test ids starting with `prefix`: a new value, masked, for a
/// Keychain secret, or a new reference for one read from a secret manager, never filled in with
/// the current one, and its expiry date as it is. Saving keeps the secret's id and name, so
/// whatever picked it gets the new value; with the value left empty, only the expiry date
/// changes. `note` says more, under the fields.
pub fn update_secret_form(
    prefix: &str,
    record: &SecretRecord,
    drafts: SecretUpdateDrafts,
    note: Option<&str>,
) -> View {
    let id = record.id.clone();
    let (placeholder, hint) = match &record.source {
        SecretSource::Keychain => (
            "New value".to_owned(),
            "Bruk never shows the current value. Leave the value empty to change only the expiry date.",
        ),
        SecretSource::Manager { .. } => (
            "New reference".to_owned(),
            "Leave the reference empty to change only the expiry date.",
        ),
    };
    let mut value_input = input(placeholder.clone())
        .test_id(&format!("{prefix}-input"))
        .flex_1()
        .value(move || drafts.value.get())
        .on_change(move |v: &str| drafts.value.set(v.to_owned()))
        .placeholder(placeholder)
        .app_class("font-mono")
        .px(px(10.0))
        .py(px(5.5))
        .rounded(px(6.5))
        .border_1()
        .border_color(palette::field_border())
        .bg(palette::card_inset_bg())
        .text_size(px(12.0))
        .text_color(palette::text_primary());
    if matches!(record.source, SecretSource::Keychain) {
        value_input = value_input.masked(true);
    }
    let hint = match note {
        Some(note) => format!("{hint} {note}"),
        None => hint.to_owned(),
    };
    view()
        .gap(px(5.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(value_input)
                .child(expiry_picker(&format!("{prefix}-expiry"), drafts.expiry))
                .child(form_button(
                    &format!("{prefix}-cancel"),
                    "Cancel",
                    false,
                    move || drafts.close(),
                ))
                .child(form_button(
                    &format!("{prefix}-save"),
                    "Save",
                    true,
                    move || {
                        store::update_secret(
                            &id,
                            &drafts.value.get_untracked(),
                            &drafts.expiry.get_untracked(),
                            move || drafts.close(),
                        );
                    },
                )),
        )
        .child(
            text(hint)
                .text_size(px(10.5))
                .text_color(palette::text_muted()),
        )
}

/// An expiry date's picker: a button showing the date, or that there is none, which opens a
/// calendar to pick it from, and beside it, while there is a date, **×** to clear it. `draft`
/// holds the date as the store takes it, YYYY-MM-DD, empty for none. The button's test id is
/// `test_id`, the clear button's `{test_id}-clear`; the calendar's days are labelled with
/// their dates (`2026-12-08`), its arrows *Previous month* and *Next month*.
pub fn expiry_picker(test_id: &str, draft: Signal<String>) -> View {
    let picked = move || parse_expiry_date(&draft.get()).ok().flatten();
    let trigger = view()
        .test_id(test_id)
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .min_w(px(170.0))
        .px(px(10.0))
        .py(px(5.5))
        .rounded(px(6.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(move || match picked() {
                Some(date) => format!("Expires {}", format_expiry_date(date)),
                None => "No expiry date".to_owned(),
            })
            .text_size(px(12.0))
            .text_color(move || {
                if picked().is_some() {
                    palette::text_primary()
                } else {
                    palette::text_muted()
                }
            }),
        );
    let picker = date_picker()
        .accessibility_label("Expiry date")
        .value(move || match picked() {
            Some(date) => DatePickerValue::from(date),
            None => DatePickerValue::Controlled(DateTime::Single(None)),
        })
        .on_change(move |picked: &PickedDate| {
            draft.set(expiry_date_input(picked.value.start().map(|at| at.date())));
        })
        .previous_accessibility_label("Previous month")
        .next_accessibility_label("Next month")
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-3 shadow-md")
        .header_class("gap-1 pb-2")
        .item_class(
            "h-8 min-w-8 px-1 items-center justify-center rounded-md text-xs text-popover-foreground hover:bg-accent focus-visible:bg-accent selected:bg-primary selected:text-primary-foreground data-today:font-semibold data-outside:text-muted-foreground disabled:opacity-40",
        )
        .render_item(calendar_item)
        .trigger(trigger);
    let clear_id = format!("{test_id}-clear");
    view()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .child(picker)
        .child(when(
            move || !draft.get().is_empty(),
            move || {
                button()
                    .test_id(&clear_id)
                    .accessibility_label("Clear the expiry date")
                    .on_press(move || draft.set(String::new()))
                    .px(px(6.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                    .child(
                        text("\u{d7}")
                            .text_size(px(13.0))
                            .text_color(palette::text_muted()),
                    )
            },
        ))
}

/// How the expiry picker's calendar draws an item: the month's name and the year over the days,
/// the days of the week, and each day's, month's or year's number or name.
fn calendar_item(entry: &CalendarEntry) -> View {
    const WEEKDAYS: [&str; 7] = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let month = |value: i32| MONTHS[(value.clamp(1, 12) - 1) as usize];
    let label = match entry.kind {
        CalendarItemKind::Previous => "\u{2039}".to_owned(),
        CalendarItemKind::Next => "\u{203a}".to_owned(),
        CalendarItemKind::MonthToggle => month(entry.value).to_owned(),
        CalendarItemKind::Month => month(entry.value)[..3].to_owned(),
        CalendarItemKind::Weekday => {
            return view().child(
                text(WEEKDAYS[entry.value.clamp(0, 6) as usize])
                    .text_size(px(11.0))
                    .text_color(palette::text_muted()),
            );
        }
        CalendarItemKind::YearToggle | CalendarItemKind::Year | CalendarItemKind::Day => {
            entry.value.to_string()
        }
    };
    view().child(text(label))
}

/// An add form's expiry date, with its label.
fn labelled_expiry_picker(test_id: &str, draft: Signal<String>) -> View {
    view()
        .gap(px(4.0))
        .child(
            text("Expiry (optional)")
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
        .child(expiry_picker(test_id, draft))
}

/// What a secret's row says about its expiry date, if it has one: the date, a warning once it's
/// [`EXPIRES_SOON_DAYS`](factory_secrets::EXPIRES_SOON_DAYS) days away or less, and an
/// error-coloured *Expired* once it has passed.
pub fn expiry_note(record: &SecretRecord) -> Option<View> {
    let state = record.expiry_state(local_today());
    let label = state.label()?;
    let (bg, border, fg) = match state {
        ExpiryState::Expired(_) => (
            palette::pill_error_bg(),
            palette::pill_error_border(),
            palette::pill_error_text(),
        ),
        ExpiryState::Soon { .. } => (
            palette::pill_warning_bg(),
            palette::pill_warning_border(),
            palette::pill_warning_text(),
        ),
        ExpiryState::Later(_) | ExpiryState::None => {
            return Some(
                view().child(
                    text(label)
                        .text_size(px(11.0))
                        .text_color(palette::text_muted()),
                ),
            );
        }
    };
    Some(
        view()
            .px(px(6.0))
            .py(px(1.5))
            .rounded(px(4.0))
            .border_1()
            .border_color(border)
            .bg(bg)
            .child(
                text(label)
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg),
            ),
    )
}

/// A form's button whose test id is made at run time.
fn form_button(
    test_id: &str,
    label: &'static str,
    primary: bool,
    on_press: impl Fn() + 'static,
) -> View {
    let button = button()
        .test_id(test_id)
        .accessibility_label(label)
        .on_press(on_press)
        .px(px(11.0))
        .py(px(5.5))
        .rounded(px(7.0))
        .active(|s| s.opacity(0.8));
    let button = if primary {
        button.bg(palette::nav_active_bg()).child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::nav_active_fg()),
        )
    } else {
        button
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .child(
                text(label)
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            )
    };
    view().child(button)
}

fn messages_strip() -> View {
    let mut strip = view().gap(px(4.0));
    if let Some(err) = store::secrets_error() {
        strip = strip.child(
            text(err)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::destructive_text()),
        );
    }
    if let Some(fb) = store::secrets_feedback() {
        strip = strip.child(
            text(fb)
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    }
    strip
}

fn grouped_card(title: &'static str) -> View {
    view()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(
            view().px(px(16.0)).py(px(10.0)).child(
                text(title)
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_secondary()),
            ),
        )
}

fn grouped_card_with_action(
    title: &'static str,
    subtitle: &'static str,
    action: impl IntoElement,
) -> View {
    view()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(16.0))
                .py(px(10.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(2.0))
                        .child(
                            text(title)
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_secondary()),
                        )
                        .child(
                            text(subtitle)
                                .text_size(px(11.5))
                                .text_color(palette::text_muted()),
                        ),
                )
                .child(action),
        )
}

fn card_divider() -> impl IntoElement {
    view().h(px(1.0)).w_full().bg(palette::divider_color())
}

fn source_badge(label: &str) -> View {
    view()
        .px(px(6.0))
        .py(px(1.5))
        .rounded(px(4.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::tag_pill_bg())
        .child(
            text(label.to_owned())
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
}

/// A choice among a few, shown as a pill. Its label is cut with an ellipsis if the pill is given
/// less room than it needs, which only one that can shrink (`flex_shrink`) ever is.
fn pill_toggle(
    test_id: &str,
    label: &str,
    active: impl Fn() -> bool + Clone + 'static,
    on_press: impl Fn() + 'static,
) -> nsh_base::RadioElement {
    let border = active.clone();
    let background = active.clone();
    nsh_base::radio()
        .focus_visible(crate::controls::focus_ring)
        .test_id(test_id)
        .accessibility_label(label.to_owned())
        .checked(active.clone())
        .on_change(move |_: &bool| on_press())
        .px(px(8.5))
        .py(px(4.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if border() {
                palette::card_selected_border()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if background() {
                palette::card_selected_bg()
            } else {
                palette::control_bg()
            }
        })
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(label.to_owned())
                .shrink_and_truncate()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if active() {
                        palette::link_blue()
                    } else {
                        palette::text_secondary()
                    }
                }),
        )
}

fn small_action_button(
    test_id: &str,
    label: &str,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .on_press(on_press)
        .px(px(8.0))
        .py(px(3.5))
        .rounded(px(5.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(label.to_owned())
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

fn secondary_button(
    test_id: &'static str,
    label: &'static str,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .accessibility_label(label)
        .on_press(on_press)
        .px(px(11.0))
        .py(px(5.5))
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

fn primary_button(
    test_id: &'static str,
    label: &'static str,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .accessibility_label(label)
        .on_press(on_press)
        .px(px(12.0))
        .py(px(5.5))
        .rounded(px(7.0))
        .bg(palette::nav_active_bg())
        .active(|s| s.opacity(0.8))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::nav_active_fg()),
        )
}
