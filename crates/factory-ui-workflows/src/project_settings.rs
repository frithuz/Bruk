//! Project Settings view inside the main panel with section sidebar and detail panes.
//!
//! Default `Issues & intake` pane matches `05 ProjectSettings.png`.

use factory_config::{PreferencesTab, ProjectIntakeRule, ProjectSettingsTab, SandboxRequestAnswer};
use factory_module_api::issues::{
    DEFAULT_TRUSTED_AUTHORS, IssueFilterClause, IssueFilterQualifier, find_qualifier, standard,
};
use factory_types::{AgentProviderId, IssueSourceAuthMode, IssueSourceKind, ProjectSandboxMode};
use factory_ui_common::{
    secrets::{SecretUpdateDrafts, update_secret_button, update_secret_form},
    settings_form::{SettingsForm, SettingsFormState},
};
use nsh_base::{SelectItem, SelectValue, button, input, select};
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::{icons, long_text::TextInRow, palette};

/// Main-panel Project Settings split view: section rail on the left, settings content on the right.
pub fn project_settings_view() -> impl IntoElement {
    view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .bg(palette::canvas_bg())
        .text_color(palette::text_primary())
        .child(when(
            || store::selected_project().is_none(),
            project_settings_empty_state,
        ))
        .child(when(
            || store::selected_project().is_some(),
            || {
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .flex_row()
                    .child(settings_sidebar())
                    .child(settings_content_pane())
            },
        ))
}

fn project_settings_empty_state() -> impl IntoElement {
    view()
        .test_id("project-settings-empty-state")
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
            text("Register a local repository to configure its issue source, intake rules, and environment.")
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
}

// --- Left Section Rail ------------------------------------------------------------------

fn settings_sidebar() -> impl IntoElement {
    let mut rail = view()
        .w(px(196.0))
        .flex_shrink_0()
        .bg(palette::canvas_bg())
        .border_r_1()
        .border_color(palette::border_color())
        .px(px(10.0))
        .py(px(12.0))
        .gap(px(2.0));

    for tab in ProjectSettingsTab::ALL {
        rail = rail.child(sidebar_tab_item(*tab));
    }

    rail
}

fn sidebar_tab_item(tab: ProjectSettingsTab) -> impl IntoElement {
    let is_active = move || store::project_settings_tab() == tab;
    let test_id = match tab {
        ProjectSettingsTab::General => "ps-tab-general",
        ProjectSettingsTab::IssuesAndIntake => "ps-tab-issues-intake",
        ProjectSettingsTab::Providers => "ps-tab-providers",
        ProjectSettingsTab::Workflows => "ps-tab-workflows",
        ProjectSettingsTab::Environment => "ps-tab-environment",
        ProjectSettingsTab::McpServers => "ps-tab-mcp-servers",
        ProjectSettingsTab::AgentsAndLimits => "ps-tab-agents-limits",
    };

    button()
        .test_id(test_id)
        .accessibility_label(tab.label())
        .on_press(move || store::set_project_settings_tab(tab))
        .w_full()
        .rounded(px(7.0))
        .px(px(10.0))
        .py(px(7.0))
        .items_start()
        .bg(move || {
            if is_active() {
                palette::nav_active_bg()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .hover(move |s| {
            if is_active() {
                s
            } else {
                s.bg(palette::sidebar_hover_bg())
            }
        })
        .active(|s| s.opacity(0.85))
        .child(
            text(tab.label())
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if is_active() {
                        palette::nav_active_fg()
                    } else {
                        palette::text_primary()
                    }
                }),
        )
}

fn settings_content_pane() -> impl IntoElement {
    view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .bg(palette::canvas_bg())
        .child(when(
            || store::project_settings_tab() == ProjectSettingsTab::General,
            general_tab,
        ))
        .child(when(
            || store::project_settings_tab() == ProjectSettingsTab::IssuesAndIntake,
            issues_and_intake_tab,
        ))
        .child(when(
            || store::project_settings_tab() == ProjectSettingsTab::Providers,
            providers_tab,
        ))
        .child(when(
            || store::project_settings_tab() == ProjectSettingsTab::Workflows,
            workflows_tab,
        ))
        .child(when(
            || store::project_settings_tab() == ProjectSettingsTab::Environment,
            environment_tab,
        ))
        .child(when(
            || store::project_settings_tab() == ProjectSettingsTab::McpServers,
            factory_ui_common::mcp::project_mcp_tab,
        ))
        .child(when(
            || store::project_settings_tab() == ProjectSettingsTab::AgentsAndLimits,
            agents_and_limits_tab,
        ))
}

// --- Issues & Intake Tab (matching 05 ProjectSettings.png) ------------------------------
//
// Issue sources come from modules (`issues.backend`): one card per source a module that is on
// contributes, with the module named on it (test id `ps-source-<source id>`). A source's settings
// are drawn from its schema by the shared settings form (test ids `ps-source-setting-<field id>`);
// `ps-source-sync-btn` is its *Test & Sync*.

fn issues_and_intake_tab() -> impl IntoElement {
    let add_rule_open = signal(false);
    let draft_rule_label = signal(String::new());
    let draft_rule_workflow = signal("Fix issue".to_owned());
    // Created once, outside anything drawn again, so typed text survives redraws.
    let form = SettingsFormState::new();

    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .px(px(26.0))
            .py(px(22.0))
            .gap(px(20.0))
            .child(issue_source_section(form))
            .child(intake_rules_section(
                add_rule_open,
                draft_rule_label,
                draft_rule_workflow,
            ))
            .child(trusted_authors_card())
            .child(auto_start_card())
            .child(issue_check_card())
            .child(update_issue_fieldset())
            .child(settings_messages_strip()),
    )
}

/// The qualifiers the active project's issue source offers, for the intake editors. A source
/// that offers none, or that no module that is on contributes, gets the standard label filter,
/// so rules can still be written.
fn active_qualifiers() -> Vec<IssueFilterQualifier> {
    let qualifiers = store::active_project_settings()
        .issue_source()
        .map(|source| store::issue_source_qualifiers(&source, factory_types::WorkKind::Issue))
        .unwrap_or_default();
    if qualifiers.is_empty() {
        vec![
            IssueFilterQualifier::new(standard::LABEL, "Has label", "Issue label")
                .with_placeholder("e.g. security"),
        ]
    } else {
        qualifiers
    }
}

/// A clause for the qualifier `id` of the active project's source, tidied as the source says.
fn clause_for(id: &str, value: String, negated: bool) -> IssueFilterClause {
    match find_qualifier(&active_qualifiers(), id) {
        Some(qualifier) => IssueFilterClause::new(qualifier, value, negated),
        None => IssueFilterClause::standard(id, value, negated),
    }
}

fn issue_source_section(form: SettingsFormState) -> impl IntoElement {
    view()
        .gap(px(12.0))
        .child(section_heading(
            "Issue source",
            "Where this project's work comes from. Each project uses one source.",
        ))
        .child(dynamic(move || {
            let selected = store::active_project_settings().issue_source();
            let mut cards = view().flex_row().gap(px(12.0));
            let sources = store::issue_sources();
            for source in &sources {
                let id = source.descriptor.id.as_str().to_owned();
                let kind = IssueSourceKind::Module(id.clone());
                cards = cards.child(source_option_card(SourceCard {
                    test_id: format!("ps-source-{id}"),
                    badge: source.descriptor.badge.clone(),
                    title: source.descriptor.name.clone(),
                    description: source.descriptor.description.clone(),
                    module: Some(source.module_name.clone()),
                    selected: selected.as_ref() == Some(&kind),
                    disabled: false,
                    kind,
                }));
            }
            // The project's source when no module that is on offers it any more.
            let Some(selected) = selected else {
                return cards;
            };
            let id = selected.module_source();
            if !sources.iter().any(|s| s.descriptor.id.as_str() == id) {
                cards = cards.child(source_option_card(SourceCard {
                    test_id: format!("ps-source-{id}"),
                    badge: "?".to_owned(),
                    title: id.to_owned(),
                    description: store::issue_source_unavailable(&selected)
                        .unwrap_or_else(|| "Starting modules\u{2026}".to_owned()),
                    module: None,
                    selected: true,
                    disabled: true,
                    kind: selected.clone(),
                }));
            }
            cards
        }))
        .child(dynamic(move || module_source_details(form)))
}

struct SourceCard {
    test_id: String,
    badge: String,
    title: String,
    description: String,
    /// The module the source comes from, named on the card.
    module: Option<String>,
    selected: bool,
    disabled: bool,
    kind: IssueSourceKind,
}

fn source_option_card(card: SourceCard) -> impl IntoElement {
    let SourceCard {
        test_id,
        badge,
        title,
        description,
        module,
        selected,
        disabled,
        kind,
    } = card;
    let bg = if selected {
        palette::card_selected_bg()
    } else {
        palette::card_bg()
    };
    let border = if selected {
        palette::card_selected_border()
    } else {
        palette::border_color()
    };
    let title_color = if disabled {
        palette::text_muted()
    } else {
        palette::text_primary()
    };

    let mut body = button()
        .test_id(&test_id)
        .accessibility_label(title.clone())
        .disabled(disabled)
        .on_press(move || store::set_project_issue_source(kind.clone()))
        .flex_1()
        .min_w(px(0.0))
        .p(px(14.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .items_start()
        .gap(px(8.0))
        .hover(move |s| {
            if selected || disabled {
                s
            } else {
                s.bg(palette::card_inset_bg())
            }
        })
        .active(|s| s.opacity(0.9))
        .disabled_style(|s| s.opacity(0.65))
        // A long title is cut with an ellipsis, so the radio circle stays on the card.
        .child(
            view()
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            view()
                                .w(px(24.0))
                                .h(px(24.0))
                                .rounded(px(6.0))
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .bg(palette::provider_badge_bg())
                                .child(
                                    text(badge)
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(title_color),
                                ),
                        )
                        .child(
                            text(title)
                                .test_id(&format!("{test_id}-title"))
                                .shrink_and_truncate()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(title_color),
                        ),
                )
                .child(radio_circle(selected, disabled).test_id(&format!("{test_id}-radio"))),
        )
        .child(
            text(description)
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    if let Some(module) = module {
        body = body.child(
            text(format!("Module \u{b7} {module}"))
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_muted()),
        );
    }
    body
}

fn radio_circle(selected: bool, disabled: bool) -> View {
    let outer = view()
        .w(px(16.0))
        .h(px(16.0))
        .rounded_full()
        .flex_shrink_0()
        .items_center()
        .justify_center();

    if selected {
        outer.bg(palette::nav_active_bg()).child(
            view()
                .w(px(6.0))
                .h(px(6.0))
                .rounded_full()
                .bg(palette::nav_active_fg()),
        )
    } else {
        outer
            .border_1()
            .border_color(if disabled {
                palette::divider_color()
            } else {
                palette::border_color()
            })
            .bg(palette::card_inset_bg())
    }
}

/// A module source's settings, drawn from its schema, and its status with *Test & Sync*.
fn module_source_details(form: SettingsFormState) -> impl IntoElement {
    store::ensure_issue_source_page();
    let page = store::issue_source_page();
    let settings = store::active_project_settings();
    let unavailable = settings
        .issue_source()
        .as_ref()
        .and_then(store::issue_source_unavailable);
    let mut details = view().gap(px(12.0));
    if let Some(why) = unavailable.clone() {
        details = details.child(
            text(why)
                .test_id("ps-source-unavailable")
                .text_size(px(12.5))
                .text_color(palette::warning_text()),
        );
    } else {
        if let Some(schema) = page.schema.clone() {
            details = details.child(
                SettingsForm::new("ps-source-setting", schema, page.values.clone(), form)
                    .problems(page.problems.clone())
                    .secret_choices(store::pickable_secrets())
                    .on_manage_secrets(|| store::open_preferences_tab(PreferencesTab::Secrets))
                    .on_change(store::set_issue_source_setting)
                    .render(),
            );
        } else if page.loading {
            details = details.child(
                text("Loading the source\u{2019}s settings\u{2026}")
                    .text_size(px(12.5))
                    .text_color(palette::text_muted()),
            );
        }
        // Test & Sync waits for the settings the source needs; Demo Mode's samples have none.
        let complete = !page.loading
            && page
                .schema
                .as_ref()
                .is_none_or(|schema| schema.check_values(&page.values).is_empty());
        details = details.child(source_status_card(complete));
    }
    if let Some(error) = page.error.clone()
        && unavailable.is_none()
    {
        details = details.child(
            text(error)
                .test_id("ps-source-error")
                .text_size(px(12.5))
                .text_color(palette::destructive_text()),
        );
    }
    details
}

/// The source's status, and *Test & Sync* once its settings are complete.
fn source_status_card(complete: bool) -> impl IntoElement {
    let settings = store::active_project_settings();
    let status_text = settings.source_status_text();
    let status_ok = status_text.starts_with("Connected");
    let status_err = status_text.starts_with("Sync error");
    let syncing = store::work_queue_syncing();

    view()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(11.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .child(form_row_label("Status"))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(when(
                            move || status_ok,
                            || icons::check(palette::success_text()),
                        ))
                        .child(
                            text(status_text)
                                .flex_1()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if status_ok {
                                    palette::success_text()
                                } else if status_err {
                                    palette::destructive_text()
                                } else {
                                    palette::warning_text()
                                }),
                        ),
                ),
        )
        .child(
            button()
                .test_id("ps-source-sync-btn")
                .accessibility_label(if syncing { "Syncing…" } else { "Test & Sync" })
                .disabled(syncing || !complete)
                .on_press(store::test_and_sync_project_issue_source)
                .px(px(12.0))
                .py(px(5.5))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .disabled_style(|s| s.opacity(0.45))
                .child(
                    text(if syncing { "Syncing…" } else { "Test & Sync" })
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        )
}

// --- Pull requests (General) ----------------------------------------------------------------
//
// The repository pull requests are opened on, and how `gh` signs in to GitHub to open them.
// Issues come from the project's issue source, which signs in on its own.

fn pull_requests_section(
    token_editor_open: Signal<bool>,
    draft_token: Signal<String>,
    draft_token_expiry: Signal<String>,
) -> impl IntoElement {
    view()
        .gap(px(12.0))
        .child(section_heading(
            "Pull requests",
            "The GitHub repository runs open pull requests on, and how Bruk signs in to GitHub to open them.",
        ))
        .child(
            view()
                .test_id("ps-pull-requests-card")
                .rounded(px(10.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_bg())
                .overflow_hidden()
                .child(pull_request_rows(
                    token_editor_open,
                    draft_token,
                    draft_token_expiry,
                )),
        )
}

fn pull_request_rows(
    token_editor_open: Signal<bool>,
    draft_token: Signal<String>,
    draft_token_expiry: Signal<String>,
) -> impl IntoElement {
    view()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .px(px(16.0))
                .py(px(10.0))
                .child(form_row_label("Repository"))
                .child(
                    input()
                        .test_id("ps-github-repo")
                        .flex_1()
                        .value(|| store::active_project_settings().github_repo)
                        .on_change(store::set_project_github_repo)
                        .placeholder("owner/repository")
                        .app_class("font-mono")
                        .px(px(10.0))
                        .py(px(6.5))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::card_inset_bg())
                        .text_size(px(12.5))
                        .text_color(palette::text_primary()),
                ),
        )
        .child(card_divider())
        .child(
            view()
                .px(px(16.0))
                .py(px(10.0))
                .gap(px(10.0))
                .child(dynamic(move || {
                    let settings = store::active_project_settings();
                    // The token as it is now: a token updated in Settings › Secrets shows its
                    // new last four characters here too.
                    let (sign_in_summary, token) = store::active_project_github_sign_in();
                    let auth_mode = settings.github_auth_mode;
                    let show_token_editor = token_editor_open.get();
                    let token_expiry = token
                        .as_ref()
                        .map(|token| factory_secrets::expiry_date_input(token.expires_on))
                        .unwrap_or_default();
                    let expiry_note = token
                        .as_ref()
                        .filter(|_| auth_mode == IssueSourceAuthMode::PersonalToken)
                        .and_then(factory_ui_common::secrets::expiry_note);

                    // A summary too long for the room beside the buttons, such as a long token
                    // name's, wraps, and the expiry pill and the buttons stay whole.
                    view()
                        .test_id("ps-sign-in-row")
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
                                .gap(px(12.0))
                                .child(form_row_label("Sign-in"))
                                .child(
                                    text(sign_in_summary)
                                        .test_id("ps-sign-in-summary")
                                        .shrink_and_wrap()
                                        .text_size(px(13.0))
                                        .text_color(palette::text_primary()),
                                )
                                .child(
                                    expiry_note
                                        .map(|note| {
                                            note.test_id("ps-sign-in-expiry").flex_shrink_0()
                                        })
                                        .unwrap_or_else(view),
                                ),
                        )
                        .child(match auth_mode {
                            IssueSourceAuthMode::GitHubCli => secondary_button(
                                "ps-use-token-btn",
                                "Use a Token Instead...",
                                move || {
                                    store::clear_project_settings_messages();
                                    draft_token.set(String::new());
                                    draft_token_expiry.set(token_expiry.clone());
                                    token_editor_open.set(!show_token_editor);
                                },
                            )
                            .into_element(),
                            IssueSourceAuthMode::PersonalToken => view()
                                .test_id("ps-sign-in-actions")
                                .flex_shrink_0()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(secondary_button(
                                    "ps-update-token-btn",
                                    "Update\u{2026}",
                                    move || {
                                        store::clear_project_settings_messages();
                                        draft_token.set(String::new());
                                        draft_token_expiry.set(token_expiry.clone());
                                        token_editor_open.set(!show_token_editor);
                                    },
                                ))
                                .child(secondary_button(
                                    "ps-use-gh-cli-btn",
                                    "Use GitHub CLI",
                                    move || {
                                        token_editor_open.set(false);
                                        store::use_project_github_cli();
                                    },
                                ))
                                .into_element(),
                        })
                }))
                .child(when(
                    move || token_editor_open.get(),
                    move || {
                        let save_token = move || {
                            let raw = draft_token.get_untracked();
                            let expiry = draft_token_expiry.get_untracked();
                            // Once the Keychain is done, the editor may be gone.
                            store::set_project_github_token(&raw, &expiry, move || {
                                draft_token.try_set(String::new());
                                draft_token_expiry.try_set(String::new());
                                token_editor_open.try_set(false);
                            });
                        };
                        let existing_pats = store::github_token_credentials();
                        let today = factory_secrets::local_today();
                        let current_pat_id = store::active_project_settings().github_pat_id;
                        let mut editor = view().pl(px(152.0)).gap(px(8.0));
                        if !existing_pats.is_empty() {
                            // The tokens go on to more lines when they don't fit, so each can be
                            // picked, and a token's label too long for a line of its own is cut
                            // with an ellipsis.
                            let mut picker = view()
                                .test_id("ps-saved-tokens")
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    text("Saved tokens:")
                                        .flex_shrink_0()
                                        .text_size(px(11.5))
                                        .text_color(palette::text_muted()),
                                );
                            for pat in existing_pats {
                                let pid = pat.id.clone();
                                let selected = current_pat_id.as_deref() == Some(pid.as_str());
                                let expiry = pat.expiry_state(today);
                                let label = match expiry.notice() {
                                    Some(notice) => format!("{} \u{b7} {notice}", pat.name),
                                    None => pat.name.clone(),
                                };
                                picker = picker.child(
                                    button()
                                        .test_id(&format!("ps-select-pat-{}", pat.name))
                                        .on_press(move || {
                                            store::select_project_github_pat(&pid);
                                            draft_token.set(String::new());
                                            token_editor_open.set(false);
                                        })
                                        .flex_shrink(1.0)
                                        .min_w(px(0.0))
                                        .px(px(8.0))
                                        .py(px(3.5))
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(if selected {
                                            palette::card_selected_border()
                                        } else {
                                            palette::border_color()
                                        })
                                        .bg(if selected {
                                            palette::card_selected_bg()
                                        } else {
                                            palette::control_bg()
                                        })
                                        .child(
                                            text(label)
                                                .shrink_and_truncate()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(if expiry.is_expired() {
                                                    palette::destructive_text()
                                                } else if expiry.is_soon() {
                                                    palette::pill_warning_text()
                                                } else if selected {
                                                    palette::link_blue()
                                                } else {
                                                    palette::text_primary()
                                                }),
                                        ),
                                );
                            }
                            editor = editor.child(picker);
                        }
                        editor.child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    input()
                                        .test_id("ps-token-input")
                                        .masked(true)
                                        .flex_1()
                                        .value(move || draft_token.get())
                                        .on_change(move |v: &str| draft_token.set(v.to_owned()))
                                        .placeholder("ghp_...")
                                        .app_class("font-mono")
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .rounded(px(7.0))
                                        .border_1()
                                        .border_color(palette::border_color())
                                        .bg(palette::card_inset_bg())
                                        .text_size(px(12.5))
                                        .text_color(palette::text_primary()),
                                )
                                .child(factory_ui_common::secrets::expiry_picker(
                                    "ps-token-expiry",
                                    draft_token_expiry,
                                ))
                                .child(secondary_button("ps-token-cancel", "Cancel", move || {
                                    draft_token.set(String::new());
                                    draft_token_expiry.set(String::new());
                                    store::clear_project_settings_messages();
                                    token_editor_open.set(false);
                                }))
                                .child(primary_button("ps-token-save", "Save Token", save_token)),
                        )
                    },
                )),
        )
}

fn intake_rules_section(
    add_rule_open: Signal<bool>,
    draft_rule_label: Signal<String>,
    draft_rule_workflow: Signal<String>,
) -> impl IntoElement {
    let concurrency_draft = signal(
        store::active_project_settings()
            .max_concurrent_runs
            .to_string(),
    );
    let add_filter_open = signal(false);
    let draft_filter_qualifier = signal(active_qualifiers()[0].id.clone());
    let draft_filter_negated = signal(false);
    let draft_filter_value = signal(String::new());

    let draft_rule_qualifier = signal(active_qualifiers()[0].id.clone());
    let draft_rule_negated = signal(false);
    let draft_rule_clauses = signal(Vec::<IssueFilterClause>::new());

    view()
        .gap(px(12.0))
        .child(
            view()
                .gap(px(3.0))
                .child(
                    text("Intake rules")
                        .text_size(px(14.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(|| store::active_project_settings().intake_rules_subtitle(&active_qualifiers()))
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(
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
                        .gap(px(12.0))
                        .px(px(16.0))
                        .py(px(9.5))
                        .child(form_row_label("Fallback workflow"))
                        .child(
                            input()
                                .test_id("ps-fallback-workflow")
                                .flex_1()
                                .value(|| store::active_project_settings().fallback_workflow_name())
                                .on_change(store::set_project_fallback_workflow)
                                .placeholder("e.g. Triage new issues (optional)")
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::card_inset_bg())
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                        ),
                )
                // Intake sends issues only to a workflow an issue can run.
                .child(dynamic(|| {
                    let fallback = store::active_project_settings().fallback_workflow_name();
                    match store::intake_workflow_problem(&fallback) {
                        Some(problem) => view()
                            .px(px(16.0))
                            .pb(px(10.0))
                            .child(
                                text(format!(
                                    "{problem} Issues the fallback sends there wait in the Work Queue."
                                ))
                                .test_id("ps-fallback-problem")
                                .text_size(px(12.0))
                                .text_color(palette::pill_warning_text()),
                            )
                            .into_element(),
                        None => view().into_element(),
                    }
                }))
                .child(card_divider())
                .child(
                    view()
                        .px(px(16.0))
                        .py(px(10.0))
                        .gap(px(9.0))
                        .child(dynamic(move || {
                            let settings = store::active_project_settings();
                            let query_preview = settings.intake_filter_preview();

                            let mut header = view()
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
                                        .gap(px(12.0))
                                        .child(form_row_label("Search filters"))
                                        .child(
                                            text(if settings.intake_filters.is_empty() {
                                                "Optional — narrow what becomes work with the issue source's filters: labels, assignees, authors, milestones, exclusions and more."
                                                    .to_owned()
                                            } else {
                                                format!("Query: {query_preview}")
                                            })
                                            .flex_1()
                                            .app_class(if settings.intake_filters.is_empty() {
                                                ""
                                            } else {
                                                "font-mono"
                                            })
                                            .text_size(px(12.0))
                                            .text_color(palette::text_muted()),
                                        ),
                                )
                                .child(secondary_button("ps-add-filter-btn", "Add Filter", move || {
                                    store::clear_project_settings_messages();
                                    draft_filter_value.set(String::new());
                                    draft_filter_negated.set(false);
                                    add_filter_open.update(|open| *open = !*open);
                                }));

                            if !settings.intake_filters.is_empty() {
                                let mut chips = view()
                                    .pl(px(152.0))
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0));
                                for (idx, clause) in settings.intake_filters.iter().enumerate() {
                                    let remove_id = format!("ps-remove-filter-{idx}");
                                    let token = clause.token();
                                    chips = chips.child(
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .px(px(8.5))
                                            .py(px(3.5))
                                            .rounded(px(6.5))
                                            .border_1()
                                            .border_color(palette::border_color())
                                            .bg(palette::card_inset_bg())
                                            .child(
                                                text(token.clone())
                                                    .app_class("font-mono")
                                                    .text_size(px(11.5))
                                                    .text_color(palette::text_primary()),
                                            )
                                            .child(
                                                button()
                                                    .test_id(&remove_id)
                                                    .accessibility_label(format!(
                                                        "Remove filter {token}"
                                                    ))
                                                    .on_press(move || {
                                                        store::remove_project_intake_filter(idx);
                                                    })
                                                    .px(px(3.0))
                                                    .rounded(px(4.0))
                                                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                                                    .child(
                                                        text("×")
                                                            .text_size(px(12.0))
                                                            .text_color(palette::text_muted()),
                                                    ),
                                            ),
                                    );
                                }
                                header = view().gap(px(8.0)).child(header).child(chips);
                            }
                            header
                        }))
                        .child(when(
                            move || add_filter_open.get(),
                            move || {
                                let save_filter = move || {
                                    let q = draft_filter_qualifier.get_untracked();
                                    let neg = draft_filter_negated.get_untracked();
                                    let val = draft_filter_value.get_untracked();
                                    let clause = clause_for(&q, val, neg);
                                    if store::add_project_intake_filter(clause) {
                                        draft_filter_value.set(String::new());
                                        draft_filter_negated.set(false);
                                        add_filter_open.set(false);
                                    }
                                };

                                view()
                                    .pl(px(152.0))
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(qualifier_select(
                                        "ps-filter-qualifier",
                                        "Filter qualifier",
                                        draft_filter_qualifier,
                                        draft_filter_negated,
                                    ))
                                    .child(negate_toggle_button(
                                        "ps-filter-negate",
                                        draft_filter_qualifier,
                                        draft_filter_negated,
                                    ))
                                    .child(dynamic(move || {
                                        let q = draft_filter_qualifier.get();
                                        let placeholder = find_qualifier(&active_qualifiers(), &q)
                                            .and_then(|def| def.placeholder.clone())
                                            .unwrap_or_default();
                                        input()
                                            .test_id("ps-filter-value")
                                            .flex_1()
                                            .value(move || draft_filter_value.get())
                                            .on_change(move |v: &str| {
                                                draft_filter_value.set(v.to_owned());
                                            })
                                            .placeholder(placeholder)
                                            .app_class("font-mono")
                                            .px(px(10.0))
                                            .py(px(6.0))
                                            .rounded(px(7.0))
                                            .border_1()
                                            .border_color(palette::border_color())
                                            .bg(palette::card_inset_bg())
                                            .text_size(px(12.5))
                                            .text_color(palette::text_primary())
                                    }))
                                    .child(secondary_button("ps-filter-cancel", "Cancel", move || {
                                        store::clear_project_settings_messages();
                                        add_filter_open.set(false);
                                    }))
                                    .child(primary_button("ps-filter-save", "Add", save_filter))
                            },
                        )),
                ),
        )
        .child(dynamic(move || {
            let settings = store::active_project_settings();
            let show_remove = add_rule_open.get();

            let mut table = view()
                .test_id("ps-intake-rules-table")
                .rounded(px(10.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_bg())
                .overflow_hidden()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .px(px(16.0))
                        .py(px(9.0))
                        .bg(palette::card_inset_bg())
                        .child(
                            view().w(px(56.0)).flex_shrink_0().child(
                                text("Order")
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text_muted()),
                            ),
                        )
                        .child(
                            view().flex_1().min_w(px(0.0)).child(
                                text("When the issue")
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text_muted()),
                            ),
                        )
                        .child(
                            view().w(px(230.0)).flex_shrink_0().child(
                                text("Run workflow")
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text_muted()),
                            ),
                        ),
                );

            if settings.intake_rules.is_empty() {
                table = table.child(card_divider()).child(
                    view().px(px(16.0)).py(px(14.0)).child(
                        text("No intake rules configured yet. Add a rule to route labeled issues to a workflow.")
                            .text_size(px(12.5))
                            .text_color(palette::text_muted()),
                    ),
                );
            } else {
                for (idx, rule) in settings.intake_rules.iter().enumerate() {
                    table = table
                        .child(card_divider())
                        .child(intake_rule_row(idx + 1, rule, show_remove));
                }
            }
            table
        }))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(secondary_button("ps-add-rule-btn", "Add Rule", move || {
                    store::clear_project_settings_messages();
                    draft_rule_qualifier.set(active_qualifiers()[0].id.clone());
                    draft_rule_negated.set(false);
                    draft_rule_clauses.set(Vec::new());
                    draft_rule_label.set(String::new());
                    draft_rule_workflow.set("Fix issue".to_owned());
                    add_rule_open.update(|open| *open = !*open);
                }))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            text("Runs at once for this project")
                                .text_size(px(12.5))
                                .text_color(palette::text_muted()),
                        )
                        .child(
                            input()
                                .test_id("ps-concurrency-input")
                                .w(px(62.0))
                                .value(move || concurrency_draft.get())
                                .on_change(move |v: &str| {
                                    concurrency_draft.set(v.to_owned());
                                    if !v.trim().is_empty() {
                                        store::set_project_max_concurrent_runs_str(v);
                                    }
                                })
                                .px(px(10.0))
                                .py(px(5.5))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::card_inset_bg())
                                .text_size(px(12.5))
                                .tabular_nums()
                                .text_color(palette::text_primary()),
                        ),
                ),
        )
        .child(when(
            move || add_rule_open.get(),
            move || {
                let stage_current_clause = move || {
                    let q = draft_rule_qualifier.get_untracked();
                    let neg = draft_rule_negated.get_untracked();
                    let val = draft_rule_label.get_untracked();
                    let clause = clause_for(&q, val, neg);
                    if !clause.is_empty() {
                        draft_rule_clauses.update(|list| {
                            let key = clause.dedupe_key();
                            if !list.iter().any(|c| c.dedupe_key() == key) {
                                list.push(clause);
                            }
                        });
                        draft_rule_label.set(String::new());
                        draft_rule_negated.set(false);
                    }
                };

                let save_rule = move || {
                    let mut clauses = draft_rule_clauses.get_untracked();
                    let q = draft_rule_qualifier.get_untracked();
                    let neg = draft_rule_negated.get_untracked();
                    let val = draft_rule_label.get_untracked();
                    let current = clause_for(&q, val, neg);
                    if !current.is_empty() {
                        let key = current.dedupe_key();
                        if !clauses.iter().any(|c| c.dedupe_key() == key) {
                            clauses.push(current);
                        }
                    }
                    let workflow = draft_rule_workflow.get_untracked();
                    let ok = if clauses.len() == 1 && clauses[0].is_label() {
                        store::add_project_intake_rule(&clauses[0].value, &workflow)
                    } else {
                        store::add_project_intake_rule_with_clauses(clauses, &workflow)
                    };
                    if ok {
                        draft_rule_label.set(String::new());
                        draft_rule_clauses.set(Vec::new());
                        draft_rule_negated.set(false);
                        add_rule_open.set(false);
                    }
                };

                view()
                    .p(px(14.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::card_bg())
                    .gap(px(10.0))
                    .child(
                        text("Add intake rule")
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_secondary()),
                    )
                    .child(dynamic(move || {
                        let staged = draft_rule_clauses.get();
                        if staged.is_empty() {
                            return view().into_element();
                        }
                        let mut chips = view().flex_row().flex_wrap().items_center().gap(px(6.0));
                        for (idx, clause) in staged.iter().enumerate() {
                            let label = clause.summary_in(&active_qualifiers());
                            chips = chips.child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .px(px(8.5))
                                    .py(px(3.5))
                                    .rounded(px(6.5))
                                    .border_1()
                                    .border_color(palette::border_color())
                                    .bg(palette::card_inset_bg())
                                    .child(
                                        text(label)
                                            .text_size(px(11.5))
                                            .text_color(palette::text_primary()),
                                    )
                                    .child(
                                        button()
                                            .on_press(move || {
                                                draft_rule_clauses.update(|list| {
                                                    if idx < list.len() {
                                                        list.remove(idx);
                                                    }
                                                });
                                            })
                                            .px(px(3.0))
                                            .rounded(px(4.0))
                                            .hover(|s| s.bg(palette::subtle_surface_bg()))
                                            .child(
                                                text("×")
                                                    .text_size(px(12.0))
                                                    .text_color(palette::text_muted()),
                                            ),
                                    ),
                            );
                        }
                        chips.into_element()
                    }))
                    .child(
                        view()
                            .flex_row()
                            .items_end()
                            .gap(px(10.0))
                            .child(
                                view()
                                    .gap(px(4.0))
                                    .child(
                                        text("Filter by")
                                            .text_size(px(11.5))
                                            .text_color(palette::text_muted()),
                                    )
                                    .child(
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(qualifier_select(
                                                "ps-new-rule-qualifier",
                                                "Rule filter qualifier",
                                                draft_rule_qualifier,
                                                draft_rule_negated,
                                            ))
                                            .child(negate_toggle_button(
                                                "ps-new-rule-negate",
                                                draft_rule_qualifier,
                                                draft_rule_negated,
                                            )),
                                    ),
                            )
                            .child(dynamic(move || {
                                let q = draft_rule_qualifier.get();
                                let def = find_qualifier(&active_qualifiers(), &q).cloned();
                                let field_label = def
                                    .as_ref()
                                    .map_or_else(|| q.clone(), |def| def.field_label.clone());
                                let placeholder = def
                                    .and_then(|def| def.placeholder)
                                    .unwrap_or_default();
                                view()
                                    .flex_1()
                                    .gap(px(4.0))
                                    .child(
                                        text(field_label)
                                            .text_size(px(11.5))
                                            .text_color(palette::text_muted()),
                                    )
                                    .child(
                                        input()
                                            .test_id("ps-new-rule-label")
                                            .value(move || draft_rule_label.get())
                                            .on_change(move |v: &str| {
                                                draft_rule_label.set(v.to_owned());
                                            })
                                            .placeholder(placeholder)
                                            .px(px(10.0))
                                            .py(px(6.0))
                                            .rounded(px(7.0))
                                            .border_1()
                                            .border_color(palette::border_color())
                                            .bg(palette::card_inset_bg())
                                            .text_size(px(12.5))
                                            .text_color(palette::text_primary()),
                                    )
                            }))
                            .child(secondary_button(
                                "ps-new-rule-add-clause",
                                "+ And",
                                stage_current_clause,
                            ))
                            .child(
                                view()
                                    .flex_1()
                                    .gap(px(4.0))
                                    .child(
                                        text("Run workflow")
                                            .text_size(px(11.5))
                                            .text_color(palette::text_muted()),
                                    )
                                    .child(
                                        input()
                                            .test_id("ps-new-rule-workflow")
                                            .value(move || draft_rule_workflow.get())
                                            .on_change(move |v: &str| {
                                                draft_rule_workflow.set(v.to_owned());
                                            })
                                            .placeholder("e.g. Fix issue")
                                            .px(px(10.0))
                                            .py(px(6.0))
                                            .rounded(px(7.0))
                                            .border_1()
                                            .border_color(palette::border_color())
                                            .bg(palette::card_inset_bg())
                                            .text_size(px(12.5))
                                            .text_color(palette::text_primary()),
                                    ),
                            ),
                    )
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap(px(8.0))
                            .child(secondary_button("ps-rule-cancel", "Cancel", move || {
                                store::clear_project_settings_messages();
                                draft_rule_clauses.set(Vec::new());
                                add_rule_open.set(false);
                            }))
                            .child(primary_button("ps-rule-save", "Save Rule", save_rule)),
                    )
            },
        ))
}

fn qualifier_select(
    test_id: &'static str,
    accessibility_label: &'static str,
    qualifier: Signal<String>,
    negated: Signal<bool>,
) -> impl IntoElement {
    let trigger = view()
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(move || {
                let id = qualifier.get();
                find_qualifier(&active_qualifiers(), &id).map_or(id, |def| def.label.clone())
            })
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_primary()),
        )
        .child(icons::chevron_down(palette::text_muted()));

    select()
        .test_id(test_id)
        .accessibility_label(accessibility_label)
        .items(|| {
            active_qualifiers()
                .into_iter()
                .map(|q| SelectItem::new(q.id, q.label))
                .collect::<Vec<_>>()
        })
        .value(move || SelectValue::from(qualifier.get()))
        .on_change(move |value: &Option<SharedString>| {
            if let Some(raw) = value.as_deref() {
                let negatable = find_qualifier(&active_qualifiers(), raw)
                    .is_some_and(IssueFilterQualifier::negatable);
                qualifier.set(raw.to_owned());
                if !negatable {
                    negated.set(false);
                }
            }
        })
        .cover(false)
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .item_class(
            "px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium",
        )
        .trigger(trigger)
}

fn negate_toggle_button(
    test_id: &'static str,
    qualifier: Signal<String>,
    negated: Signal<bool>,
) -> impl IntoElement {
    dynamic(move || {
        let q = qualifier.get();
        if !find_qualifier(&active_qualifiers(), &q).is_some_and(IssueFilterQualifier::negatable) {
            return view().into_element();
        }
        let is_negated = negated.get();
        button()
            .test_id(test_id)
            .accessibility_label(if is_negated {
                "Exclude matching issues"
            } else {
                "Include matching issues"
            })
            .on_press(move || negated.update(|n| *n = !*n))
            .h(px(30.0))
            .px(px(9.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(if is_negated {
                palette::destructive_text()
            } else {
                palette::border_color()
            })
            .bg(if is_negated {
                palette::card_selected_bg()
            } else {
                palette::control_bg()
            })
            .items_center()
            .justify_center()
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .child(
                text(if is_negated { "Not" } else { "Is" })
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if is_negated {
                        palette::destructive_text()
                    } else {
                        palette::text_secondary()
                    }),
            )
            .into_element()
    })
}

fn intake_rule_row(order: usize, rule: &ProjectIntakeRule, show_remove: bool) -> impl IntoElement {
    let rule_id = rule.id;
    let can_remove = !rule.is_fallback() && (show_remove || rule.id >= 4);
    // Intake sends issues only to a workflow an issue can run.
    let problem = store::intake_workflow_problem(&rule.workflow_name);

    let row = view()
        .flex_row()
        .items_center()
        .px(px(16.0))
        .py(px(11.0))
        .child(
            view().w(px(56.0)).flex_shrink_0().child(
                text(order.to_string())
                    .text_size(px(13.0))
                    .tabular_nums()
                    .text_color(palette::text_muted()),
            ),
        )
        .child(
            view().flex_1().min_w(px(0.0)).child(
                text(rule.condition_text(&active_qualifiers()))
                    .text_size(px(13.0))
                    .text_color(palette::text_primary()),
            ),
        )
        // A long workflow name is cut with an ellipsis, so Remove stays whole in the column.
        .child(
            view()
                .test_id(&format!("ps-rule-workflow-column-{rule_id}"))
                .w(px(230.0))
                .flex_shrink_0()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(rule.workflow_name.clone())
                        .test_id(&format!("ps-rule-workflow-{rule_id}"))
                        .shrink_and_truncate()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(when(
                    move || can_remove,
                    move || {
                        let remove_id = format!("ps-remove-rule-{rule_id}");
                        button()
                            .test_id(&remove_id)
                            .accessibility_label(format!("Remove rule {order}"))
                            .on_press(move || store::remove_project_intake_rule(rule_id))
                            .flex_shrink_0()
                            .px(px(7.0))
                            .py(px(2.5))
                            .rounded(px(5.0))
                            .hover(|s| s.bg(palette::subtle_surface_bg()))
                            .child(
                                text("Remove")
                                    .text_size(px(11.0))
                                    .text_color(palette::destructive_text()),
                            )
                    },
                )),
        );
    let mut block = view().child(row);
    if let Some(problem) = problem {
        block = block.child(
            view().px(px(16.0)).pb(px(10.0)).child(
                text(format!(
                    "{problem} Issues this rule sends there wait in the Work Queue."
                ))
                .test_id(&format!("ps-rule-problem-{rule_id}"))
                .text_size(px(12.0))
                .text_color(palette::pill_warning_text()),
            ),
        );
    }
    block
}

/// What's under the trusted authors switch when the project's source has nothing of its own to say.
const TRUSTED_AUTHORS_NOTE: &str = "Anyone can open an issue. Issues from others wait in Unmatched, where you can still queue them yourself.";

/// The active project's source's words for the authors it trusts, and what it says under the
/// switch: Bruk's own for a source no module that is on offers.
fn trusted_authors_words(source: Option<IssueSourceKind>) -> (String, String) {
    match source.and_then(|s| store::issue_source(s.module_source())) {
        Some(info) => (
            info.descriptor.trusted_authors_phrase().to_owned(),
            info.descriptor
                .trusted_authors_note()
                .unwrap_or(TRUSTED_AUTHORS_NOTE)
                .to_owned(),
        ),
        None => (
            DEFAULT_TRUSTED_AUTHORS.to_owned(),
            TRUSTED_AUTHORS_NOTE.to_owned(),
        ),
    }
}

fn trusted_authors_card() -> impl IntoElement {
    dynamic(|| {
        let settings = store::active_project_settings();
        let checked = settings
            .sources
            .first()
            .is_none_or(|s| s.settings.trusted_authors_only);
        let (trusted, note) = trusted_authors_words(settings.issue_source());
        let title = format!("Only queue issues from {trusted}");
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .px(px(16.0))
            .py(px(13.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_bg())
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap(px(2.0))
                    .child(
                        text(title.clone())
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_primary()),
                    )
                    .child(
                        text(note)
                            .text_size(px(11.5))
                            .text_color(palette::text_muted()),
                    ),
            )
            .child(macos_checkbox(
                "ps-trusted-authors-checkbox",
                title,
                checked,
                store::toggle_project_trusted_authors_only,
            ))
    })
}

fn auto_start_card() -> impl IntoElement {
    dynamic(|| {
        let checked = store::active_project_settings().auto_start_matching_work;
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .px(px(16.0))
            .py(px(13.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_bg())
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap(px(2.0))
                    .child(
                        text("Start matching work automatically")
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_primary()),
                    )
                    .child(
                        text("Off: issues wait in Ready for agents until you press Start.")
                            .text_size(px(11.5))
                            .text_color(palette::text_muted()),
                    ),
            )
            .child(macos_checkbox(
                "ps-auto-start-checkbox",
                "Start matching work automatically",
                checked,
                store::toggle_project_auto_start,
            ))
    })
}

/// How often Bruk checks the project's issue source for new issues by itself (BRUK-141).
fn issue_check_card() -> impl IntoElement {
    dynamic(|| {
        let minutes = store::active_project_settings().issue_check_minutes;
        let every = if minutes == 1 {
            "1 minute".to_owned()
        } else {
            format!("{minutes} minutes")
        };
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .px(px(16.0))
            .py(px(13.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_bg())
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap(px(2.0))
                    .child(
                        text(format!("Check for new issues every {every}"))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_primary()),
                    )
                    .child(
                        text("Once its issues have synced, Bruk syncs this project at launch and this often, whichever project is open. Sync checks now.")
                            .text_size(px(11.5))
                            .text_color(palette::text_muted()),
                    ),
            )
            .child(stepper_control(
                format!("{minutes} min"),
                "Check for new issues more often",
                "Check for new issues less often",
                || store::step_project_issue_check_minutes(-1),
                || store::step_project_issue_check_minutes(1),
            ))
    })
}

fn update_issue_fieldset() -> impl IntoElement {
    dynamic(|| {
        let settings = store::active_project_settings();
        let mut fields = view()
            .rounded(px(10.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_bg())
            .px(px(16.0))
            .pt(px(18.0))
            .pb(px(14.0))
            .gap(px(11.0))
            .child(checkbox_line(
                "ps-update-working-label",
                "Add the label agent-working while a run is active",
                settings
                    .sources
                    .first()
                    .is_some_and(|s| s.settings.add_working_label),
                store::toggle_project_add_working_label,
            ));
        // Saved, but runs don't post this comment yet.
        if factory_flags::pending_settings() {
            fields = fields.child(checkbox_line(
                "ps-update-comment-summary",
                "Comment with the run link and the final summary",
                settings.comment_with_run_summary,
                store::toggle_project_comment_summary,
            ));
        }
        // Only a GitHub Issues source's issues can be closed by a pull request.
        if settings
            .issue_source()
            .is_some_and(|s| s.pull_requests_close_issues())
        {
            fields = fields.child(checkbox_line(
                "ps-update-link-pr",
                "Link the pull request so merging closes the issue",
                settings.link_pr_closes_issue,
                store::toggle_project_link_pr_closes_issue,
            ));
        }
        view().relative().pt(px(9.0)).child(fields).child(
            view()
                .absolute()
                .top(px(0.0))
                .left(px(12.0))
                .px(px(6.0))
                .bg(palette::canvas_bg())
                .child(
                    text("Update the issue as work moves")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                ),
        )
    })
}

// --- General Tab ------------------------------------------------------------------------

fn general_tab() -> impl IntoElement {
    let token_editor_open = signal(false);
    let draft_token = signal(String::new());
    let draft_token_expiry = signal(String::new());
    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .px(px(26.0))
            .py(px(22.0))
            .gap(px(18.0))
            .child(pull_requests_section(
                token_editor_open,
                draft_token,
                draft_token_expiry,
            ))
            .child(settings_messages_strip())
            .child(dynamic(|| {
                let settings = store::active_project_settings();

                view()
                    .gap(px(18.0))
                    .child(section_heading(
                        "General",
                        "Repository location, branch conventions, and worktree lifecycle for this project.",
                    ))
                    .child(
                        grouped_card("Repository")
                            .child(card_divider())
                            .child(static_row("Project name", settings.project_name.clone(), false))
                            .child(card_divider())
                            .child(static_row("Local path", settings.root_path.clone(), true))
                            .child(card_divider())
                            .child(static_row("Git remote", settings.git_remote.clone(), true))
                            .child(card_divider())
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(12.0))
                                    .px(px(16.0))
                                    .py(px(10.0))
                                    .child(form_row_label("Default branch"))
                                    .child(
                                        input()
                                            .test_id("ps-general-branch")
                                            .flex_1()
                                            .value(settings.default_branch.clone())
                                            .on_change(store::set_project_default_branch)
                                            .app_class("font-mono")
                                            .px(px(10.0))
                                            .py(px(6.0))
                                            .rounded(px(7.0))
                                            .border_1()
                                            .border_color(palette::border_color())
                                            .bg(palette::card_inset_bg())
                                            .text_size(px(12.5))
                                            .text_color(palette::text_primary()),
                                    ),
                            ),
                    )
                    .child(
                        grouped_card("Branches & worktrees")
                            .child(card_divider())
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(12.0))
                                    .px(px(16.0))
                                    .py(px(10.0))
                                    .child(form_row_label("Branch prefix"))
                                    .child(
                                        input()
                                            .test_id("ps-general-prefix")
                                            .flex_1()
                                            .value(settings.branch_prefix.clone())
                                            .on_change(store::set_project_branch_prefix)
                                            .app_class("font-mono")
                                            .px(px(10.0))
                                            .py(px(6.0))
                                            .rounded(px(7.0))
                                            .border_1()
                                            .border_color(palette::border_color())
                                            .bg(palette::card_inset_bg())
                                            .text_size(px(12.5))
                                            .text_color(palette::text_primary()),
                                    ),
                            )
                            .child(card_divider())
                            .child(toggle_row(
                                "Run workflows in isolated git worktrees",
                                "Each run checks out a clean worktree so local edits in your primary checkout are untouched.",
                                settings.use_isolated_worktrees,
                                store::toggle_project_isolated_worktrees,
                            ))
                            .child(card_divider())
                            .child(toggle_row(
                                "Open pull requests as drafts by default",
                                "Mark new agent pull requests as draft until you review them.",
                                settings.open_prs_as_draft,
                                store::toggle_project_draft_prs,
                            ))
                            .child(card_divider())
                            .child(toggle_row(
                                "Clean up worktrees after successful runs",
                                "Remove a successful run's worktree unless it has uncommitted changes, and its branch when no commits are lost.",
                                settings.auto_cleanup_worktrees,
                                store::toggle_project_auto_cleanup_worktrees,
                            )),
                    )
                    .child(
                        grouped_card("Project status")
                            .child(card_divider())
                            .child(setting_row(
                                if settings.archived {
                                    "Project is archived"
                                } else {
                                    "Archive project"
                                },
                                "Archived projects stop automatic intake and stay read-only in run history.",
                                button()
                                    .test_id("ps-general-archive")
                                    .on_press(store::toggle_project_archived)
                                    .px(px(12.0))
                                    .py(px(5.5))
                                    .rounded(px(7.0))
                                    .border_1()
                                    .border_color(palette::border_color())
                                    .bg(palette::control_bg())
                                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                                    .active(|s| s.opacity(0.8))
                                    .child(
                                        text(if settings.archived {
                                            "Restore Project"
                                        } else {
                                            "Archive Project..."
                                        })
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if settings.archived {
                                            palette::text_primary()
                                        } else {
                                            palette::destructive_text()
                                        }),
                                    ),
                            )),
                    )
                    .child(settings_messages_strip())
            })),
    )
}

// --- Providers Tab ----------------------------------------------------------------------

fn providers_tab() -> impl IntoElement {
    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .px(px(26.0))
            .py(px(22.0))
            .gap(px(18.0))
            .child(dynamic(|| {
                let settings = store::active_project_settings();
                let prefs = store::preferences();

                // The agents added in Preferences, and the project's default even when it isn't.
                let mut provider_picker = view()
                    .flex_row()
                    .p(px(2.5))
                    .rounded(px(8.0))
                    .bg(palette::segmented_track_bg())
                    .gap(px(2.0));
                // Added or the default, in the order Bruk's modules offer them; one whose module
                // isn't loaded, or the default when its module is turned off, comes last. An added
                // agent whose module is turned off isn't offered, as Preferences doesn't list it.
                let mut choices: Vec<AgentProviderId> = store::offered_agents()
                    .into_iter()
                    .filter(|provider| {
                        prefs.agent_account_for(provider).is_some()
                            || settings.default_provider == *provider
                    })
                    .collect();
                let added = prefs
                    .agent_accounts()
                    .into_iter()
                    .map(|account| &account.provider)
                    .filter(|provider| !store::agent_turned_off(provider));
                for provider in added.chain([&settings.default_provider]) {
                    if !choices.contains(provider) {
                        choices.push(provider.clone());
                    }
                }
                for provider in choices {
                    provider_picker = provider_picker.child(segment_button(
                        store::agent_label(&provider),
                        settings.default_provider == provider,
                        move || store::set_project_default_provider(provider.clone()),
                    ));
                }

                view()
                    .gap(px(18.0))
                    .child(section_heading(
                        "Providers",
                        "Choose which provider this project uses by default.",
                    ))
                    .child(
                        grouped_card("Routing & credentials")
                            .child(card_divider())
                            .child(setting_row(
                                "Default provider",
                                "Used when a workflow step does not pin an explicit provider.",
                                provider_picker,
                            ))
                            .child(card_divider())
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(12.0))
                                    .px(px(16.0))
                                    .py(px(10.0))
                                    .child(form_row_label("Model override"))
                                    .child(
                                        input()
                                            .test_id("ps-providers-model")
                                            .flex_1()
                                            .value(settings.model_override.clone())
                                            .on_change(store::set_project_model_override)
                                            .placeholder(
                                                "Inherit provider default (e.g. claude-sonnet-4-5)",
                                            )
                                            .app_class("font-mono")
                                            .px(px(10.0))
                                            .py(px(6.0))
                                            .rounded(px(7.0))
                                            .border_1()
                                            .border_color(palette::border_color())
                                            .bg(palette::card_inset_bg())
                                            .text_size(px(12.5))
                                            .text_color(palette::text_primary()),
                                    ),
                            ),
                    )
                    .child({
                        let mut accounts_card = grouped_card("Available accounts");
                        // As Preferences lists them: not those whose module is turned off.
                        let accounts: Vec<_> = prefs
                            .agent_accounts()
                            .into_iter()
                            .filter(|account| !store::agent_turned_off(&account.provider))
                            .collect();
                        if accounts.is_empty() {
                            accounts_card = accounts_card.child(card_divider()).child(static_row(
                                "Agents",
                                "None added yet · Add one in Settings".to_owned(),
                                false,
                            ));
                        }
                        for account in accounts {
                            accounts_card = accounts_card.child(card_divider()).child(static_row(
                                store::agent_label(&account.provider),
                                format!(
                                    "{} · Inherited from Settings",
                                    prefs.agent_list_subtitle(account)
                                ),
                                false,
                            ));
                        }
                        accounts_card
                    })
                    .child(view().flex_row().justify_end().child(secondary_button(
                        "ps-open-provider-prefs",
                        "Open Provider Settings…",
                        || {
                            store::open_preferences_tab(factory_config::PreferencesTab::Providers);
                        },
                    )))
            })),
    )
}

// --- Workflows Tab ----------------------------------------------------------------------

fn workflows_tab() -> impl IntoElement {
    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .px(px(26.0))
            .py(px(22.0))
            .gap(px(18.0))
            .child(dynamic(|| {
                let settings = store::active_project_settings();
                // The files that would have been among them but didn't load, and what took
                // workflows with it (BRUK-142).
                let unloaded: Vec<_> = store::active_project_unloaded_definitions()
                    .into_iter()
                    .filter(|item| item.kind.affects_workflows())
                    .collect();

                let mut list_card = grouped_card("Discovered workflows");
                if settings.workflows.is_empty() && unloaded.is_empty() {
                    list_card = list_card.child(card_divider()).child(
                        view().px(px(16.0)).py(px(14.0)).child(
                            text("No workflow files discovered yet. Add definitions in .agents/bruk/workflows/ or create one from Workflows.")
                                .text_size(px(12.5))
                                .text_color(palette::text_muted()),
                        ),
                    );
                } else {
                    for wf in &settings.workflows {
                        let wf_name = wf.name.clone();
                        let wf_toggle_name = wf_name.clone();
                        let subtitle = format!("{} · {}", wf.file_path, wf.summary);
                        let switch_id = format!(
                            "ps-workflow-switch-{}",
                            wf_name.to_lowercase().replace(' ', "-")
                        );
                        list_card = list_card.child(card_divider()).child(toggle_row_with_id(
                            Some(switch_id),
                            wf_name,
                            subtitle,
                            wf.enabled,
                            move || store::toggle_project_workflow(&wf_toggle_name),
                        ));
                    }
                    for (index, item) in unloaded.iter().enumerate() {
                        let id = format!("ps-workflow-unloaded-{index}");
                        list_card = list_card.child(card_divider()).child(
                            view().test_id(&id).child(setting_row(
                                item.label(),
                                item.reason.clone(),
                                crate::held_back::state_pill(&format!("{id}-pill"), "Not loaded"),
                            )),
                        );
                    }
                }

                let mut defaults_card = grouped_card("Execution defaults")
                    .child(card_divider())
                    .child(static_row(
                        "Workflows folder",
                        settings.workflows_dir.clone(),
                        true,
                    ));
                // Saved, but runs don't stop for review and nothing watches the folder yet.
                if factory_flags::pending_settings() {
                    defaults_card = defaults_card
                        .child(card_divider())
                        .child(toggle_row(
                            "Require review gate before opening pull request",
                            "Pause runs for human sign-off before pushing branches or opening PRs.",
                            settings.require_review_before_pr,
                            store::toggle_project_require_review_before_pr,
                        ))
                        .child(card_divider())
                        .child(toggle_row(
                            "Reload workflow files automatically",
                            "Watch .agents/bruk/ and pick up YAML edits without restarting.",
                            settings.auto_reload_workflows,
                            store::toggle_project_auto_reload_workflows,
                        ));
                }

                view()
                    .gap(px(18.0))
                    .child(section_heading(
                        "Workflows",
                        "Workflow definitions loaded from this repository. One switched off starts no run, by Run… or through intake; runs already going finish. A file that doesn't load is listed as Not loaded, with why.",
                    ))
                    .child(list_card)
                    .child(defaults_card)
            })),
    )
}

// --- Environment Tab --------------------------------------------------------------------

fn environment_tab() -> impl IntoElement {
    let add_var_open = signal(false);
    let draft_key = signal(String::new());
    let draft_value = signal(String::new());
    let draft_secret = signal(false);
    let draft_manager = signal("keychain".to_owned());
    let draft_expiry = signal(String::new());
    let updates = SecretUpdateDrafts::new();

    let (prefill_name, _prefill_scope) = store::take_secrets_prefill();
    if let Some(name) = prefill_name {
        draft_key.set(name);
        draft_secret.set(true);
        add_var_open.set(true);
    }

    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .px(px(26.0))
            .py(px(22.0))
            .gap(px(18.0))
            .child(dynamic(move || {
                let settings = store::active_project_settings();
                let project_secrets = store::active_project_env_secrets();
                let inherited = store::active_project_inherited_app_secrets();
                let needed_mcp = store::active_project_needed_mcp_vars();
                let managers = store::available_secret_managers();
                let show_add = add_var_open.get();

                let mut vars_card = view()
                    .test_id("ps-env-vars-card")
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::card_bg())
                    .overflow_hidden()
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .px(px(16.0))
                            .py(px(9.0))
                            .bg(palette::card_inset_bg())
                            .child(
                                view().w(px(210.0)).flex_shrink_0().child(
                                    text("Variable")
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_muted()),
                                ),
                            )
                            .child(
                                view().flex_1().min_w(px(0.0)).child(
                                    text("Value / Source")
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_muted()),
                                ),
                            ),
                    );

                let plain_vars: Vec<_> = settings.env_vars.iter().collect();

                if plain_vars.is_empty() && project_secrets.is_empty() {
                    vars_card = vars_card.child(card_divider()).child(
                        view().px(px(16.0)).py(px(14.0)).child(
                            text("No project environment variables configured.")
                                .text_size(px(12.5))
                                .text_color(palette::text_muted()),
                        ),
                    );
                } else {
                    for env_var in plain_vars {
                        let var_id = env_var.id;
                        let remove_id = format!("ps-env-remove-{var_id}");
                        // A key too long for its column is cut in its middle, so its start and
                        // end both show.
                        vars_card = vars_card.child(card_divider()).child(
                            view()
                                .test_id(&format!("ps-env-row-{}", env_var.key))
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .px(px(16.0))
                                .py(px(10.0))
                                .child(
                                    view()
                                        .test_id(&format!("ps-env-key-column-{}", env_var.key))
                                        .w(px(210.0))
                                        .flex_shrink_0()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            text(env_var.key.clone())
                                                .test_id(&format!("ps-env-key-{}", env_var.key))
                                                .shrink_and_truncate_middle()
                                                .app_class("font-mono")
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette::text_primary()),
                                        ),
                                )
                                .child(
                                    text(env_var.display_value())
                                        .flex_1()
                                        .app_class("font-mono")
                                        .text_size(px(12.5))
                                        .text_color(palette::text_secondary()),
                                )
                                .child(
                                    button()
                                        .test_id(&remove_id)
                                        .accessibility_label(format!("Remove {}", env_var.key))
                                        .on_press(move || store::remove_project_env_var(var_id))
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

                    for sec in &project_secrets {
                        let sec_id = sec.id.clone();
                        let sec_id_switch = sec_id.clone();
                        let sec_id_del = sec_id.clone();
                        let is_updating = updates.is_open_for(&sec_id);
                        let exposure = sec.env_exposure().unwrap_or_default();
                        let value_text = match &sec.source {
                            factory_types::SecretSource::Keychain => {
                                if sec.state == factory_types::SecretState::NeedsValue {
                                    "Needs value".to_owned()
                                } else {
                                    sec.preview
                                        .clone()
                                        .unwrap_or_else(|| "••••••••".to_owned())
                                }
                            }
                            factory_types::SecretSource::Manager { reference, .. } => {
                                reference.clone()
                            }
                        };

                        // A name too long for its column beside its source's badge is cut in its
                        // middle, and the badge stays whole.
                        let mut sec_row = view().px(px(16.0)).py(px(10.0)).gap(px(8.0)).child(
                            view()
                                .test_id(&format!("ps-secret-row-{}", sec.name))
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .child(
                                    view()
                                        .test_id(&format!("ps-secret-name-column-{}", sec.name))
                                        .w(px(210.0))
                                        .flex_shrink_0()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            text(sec.name.clone())
                                                .test_id(&format!("ps-secret-name-{}", sec.name))
                                                .shrink_and_truncate_middle()
                                                .app_class("font-mono")
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette::text_primary()),
                                        )
                                        .child(
                                            view()
                                                .test_id(&format!("ps-secret-badge-{}", sec.name))
                                                .flex_shrink_0()
                                                .px(px(5.5))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .bg(palette::tag_pill_bg())
                                                .border_1()
                                                .border_color(palette::border_color())
                                                .child(
                                                    text(sec.source.badge_label())
                                                        .text_size(px(10.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(palette::text_secondary()),
                                                ),
                                        ),
                                )
                                .child(
                                    view()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .gap(px(1.5))
                                        .child(
                                            text(value_text)
                                                .app_class("font-mono")
                                                .text_size(px(12.0))
                                                .text_color(
                                                    if sec.state
                                                        == factory_types::SecretState::NeedsValue
                                                    {
                                                        palette::destructive_text()
                                                    } else {
                                                        palette::text_secondary()
                                                    },
                                                ),
                                        )
                                        .child(
                                            text(exposure.label())
                                                .text_size(px(10.5))
                                                .text_color(palette::text_muted()),
                                        )
                                        .child(
                                            factory_ui_common::secrets::expiry_note(sec)
                                                .unwrap_or_else(view),
                                        ),
                                )
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(when(
                                            move || !exposure.is_delivered(),
                                            {
                                                let name_for_id = sec.name.clone();
                                                let switch_id = sec_id_switch.clone();
                                                move || {
                                                    let switch_id = switch_id.clone();
                                                    button()
                                                        .test_id(&format!(
                                                            "ps-secret-deliver-{name_for_id}"
                                                        ))
                                                        .on_press(move || {
                                                            store::switch_secret_to_agent_and_steps(
                                                                &switch_id,
                                                            )
                                                        })
                                                        .px(px(7.5))
                                                        .py(px(3.0))
                                                        .rounded(px(5.0))
                                                        .border_1()
                                                        .border_color(palette::border_color())
                                                        .bg(palette::control_bg())
                                                        .hover(|s| {
                                                            s.bg(palette::subtle_surface_bg())
                                                        })
                                                        .child(
                                                            text("Switch to Agent and Steps")
                                                                .text_size(px(11.0))
                                                                .text_color(palette::text_primary()),
                                                        )
                                                }
                                            },
                                        ))
                                        .child(update_secret_button(
                                            &format!("ps-secret-update-{}", sec.name),
                                            sec,
                                            updates,
                                        ))
                                        .child(
                                            button()
                                                .test_id(&format!("ps-secret-delete-{}", sec.name))
                                                .on_press(move || {
                                                    store::delete_secret_by_id(&sec_id_del)
                                                })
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
                                ),
                        );

                        if !exposure.is_delivered() {
                            sec_row = sec_row.child(factory_ui_common::secrets::not_delivered_note());
                        }
                        if is_updating {
                            sec_row = sec_row.child(update_secret_form(
                                "ps-secret-update",
                                sec,
                                updates,
                                None,
                            ));
                        }
                        vars_card = vars_card.child(card_divider()).child(sec_row);
                    }
                }

                let mut body = view()
                    .gap(px(18.0))
                    .child(section_heading(
                        "Environment & Secrets",
                        "Plain variables and project secrets for the agent and workflow shell steps, which can read them. MCP servers' ${VAR}s are filled from them too. Secret values stay in your OS Keychain or secret manager.",
                    ))
                    .child(vars_card)
                    .child(
                        view().flex_row().items_center().justify_start().child(
                            secondary_button("ps-env-add-btn", "Add Variable", move || {
                                store::clear_project_settings_messages();
                                draft_key.set(String::new());
                                draft_value.set(String::new());
                                draft_secret.set(false);
                                draft_manager.set("keychain".to_owned());
                                draft_expiry.set(String::new());
                                add_var_open.set(!show_add);
                            }),
                        ),
                    );

                if show_add {
                    let is_secret = draft_secret.get();
                    let selected_mgr = draft_manager.get();
                    let is_keychain = selected_mgr == "keychain";
                    let current_val = draft_value.get();
                    let ws_warning =
                        is_secret && is_keychain && factory_secrets::has_surrounding_whitespace(&current_val);

                    let save_var = move || {
                        let key = draft_key.get_untracked();
                        let value = draft_value.get_untracked();
                        let secret = draft_secret.get_untracked();
                        let mgr = draft_manager.get_untracked();
                        let expiry = draft_expiry.get_untracked();
                        // Once the Keychain is done, the form may be gone.
                        let saved = move || {
                            draft_key.try_set(String::new());
                            draft_value.try_set(String::new());
                            draft_secret.try_set(false);
                            draft_expiry.try_set(String::new());
                            add_var_open.try_set(false);
                        };
                        if secret && mgr == "keychain" {
                            store::create_project_keychain_secret(&key, &value, &expiry, saved);
                        } else {
                            let added = if secret {
                                store::create_project_manager_secret(&key, &mgr, &value, &expiry)
                            } else {
                                store::add_project_env_var(&key, &value)
                            };
                            if added {
                                saved();
                            }
                        }
                    };

                    let mut val_input = input()
                        .test_id("ps-env-value-input")
                        .value(move || draft_value.get())
                        .on_change(move |v: &str| draft_value.set(v.to_owned()))
                        .placeholder(if is_secret && !is_keychain {
                            "Secret reference"
                        } else {
                            "value"
                        })
                        .app_class("font-mono")
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::card_inset_bg())
                        .text_size(px(12.5))
                        .text_color(palette::text_primary());
                    if is_secret && is_keychain {
                        val_input = val_input.masked(true);
                    }

                    let mut add_form = view()
                        .test_id("ps-env-add-form")
                        .p(px(14.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::card_bg())
                        .gap(px(10.0))
                        .child(
                            view()
                                .flex_row()
                                .gap(px(10.0))
                                .child(
                                    view()
                                        .flex_1()
                                        .gap(px(4.0))
                                        .child(
                                            text("Name")
                                                .text_size(px(11.5))
                                                .text_color(palette::text_muted()),
                                        )
                                        .child(
                                            input()
                                                .test_id("ps-env-key-input")
                                                .value(move || draft_key.get())
                                                .on_change(move |v: &str| draft_key.set(v.to_owned()))
                                                .placeholder("e.g. API_BASE_URL")
                                                .app_class("font-mono")
                                                .px(px(10.0))
                                                .py(px(6.0))
                                                .rounded(px(7.0))
                                                .border_1()
                                                .border_color(palette::border_color())
                                                .bg(palette::card_inset_bg())
                                                .text_size(px(12.5))
                                                .text_color(palette::text_primary()),
                                        ),
                                )
                                .child(
                                    view()
                                        .flex_1()
                                        .gap(px(4.0))
                                        .child(
                                            text(if is_secret && !is_keychain {
                                                "Reference"
                                            } else {
                                                "Value"
                                            })
                                            .text_size(px(11.5))
                                            .text_color(palette::text_muted()),
                                        )
                                        .child(val_input),
                                )
                                .child(if is_secret {
                                    view()
                                        .gap(px(4.0))
                                        .child(
                                            text("Expiry (optional)")
                                                .text_size(px(11.5))
                                                .text_color(palette::text_muted()),
                                        )
                                        .child(factory_ui_common::secrets::expiry_picker(
                                            "ps-env-expiry",
                                            draft_expiry,
                                        ))
                                } else {
                                    view()
                                }),
                        );

                    if ws_warning {
                        add_form = add_form.child(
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
                                .child(secondary_button("ps-env-trim-ws", "Trim whitespace", move || {
                                    draft_value.update(|v| *v = v.trim().to_owned());
                                })),
                        );
                    }

                    if is_secret {
                        // The hint and the sources share the form's width: the hint wraps, and the
                        // sources go on to more lines when they don't fit.
                        let mut opts_row = view()
                            .test_id("ps-env-secret-options")
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                text("The agent and workflow shell steps get it, and can read it.")
                                    .test_id("ps-env-secret-hint")
                                    .shrink_and_wrap()
                                    .text_size(px(11.5))
                                    .text_color(palette::text_muted()),
                            );
                        if !managers.is_empty() {
                            let mut src_row = view()
                                .test_id("ps-env-secret-sources")
                                .flex_shrink(1.0)
                                .min_w(px(0.0))
                                .flex_row()
                                .flex_wrap()
                                .justify_end()
                                .items_center()
                                .gap(px(6.0))
                                .child(segment_button("Keychain", is_keychain, move || {
                                    draft_manager.set("keychain".to_owned());
                                }));
                            for (mid, mlabel) in &managers {
                                let mid_val = mid.clone();
                                let active = selected_mgr == mid_val;
                                let label_owned = mlabel.clone();
                                src_row = src_row.child(
                                    button()
                                        .on_press(move || draft_manager.set(mid_val.clone()))
                                        .px(px(9.0))
                                        .py(px(4.5))
                                        .rounded(px(6.0))
                                        .bg(if active {
                                            palette::control_bg()
                                        } else {
                                            AdaptiveColor::TRANSPARENT
                                        })
                                        .child(
                                            text(label_owned)
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(if active {
                                                    palette::text_primary()
                                                } else {
                                                    palette::text_muted()
                                                }),
                                        ),
                                );
                            }
                            opts_row = opts_row.child(src_row);
                        }
                        add_form = add_form.child(opts_row);
                    }

                    add_form = add_form.child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(checkbox_line(
                                "ps-env-secret-checkbox",
                                "Store as secret in Keychain",
                                is_secret,
                                move || draft_secret.update(|s| *s = !*s),
                            ))
                            .child(
                                view()
                                    .flex_row()
                                    .gap(px(8.0))
                                    .child(secondary_button("ps-env-cancel", "Cancel", move || {
                                        draft_key.set(String::new());
                                        draft_value.set(String::new());
                                        draft_expiry.set(String::new());
                                        store::clear_project_settings_messages();
                                        add_var_open.set(false);
                                    }))
                                    .child(primary_button("ps-env-save", "Save Variable", save_var)),
                            ),
                    );

                    body = body.child(add_form);
                }

                // Inherited from app secrets
                if !inherited.is_empty() {
                    let mut inh_card =
                        grouped_card("Inherited from App Secrets").test_id("ps-env-inherited-card");
                    for item in inherited {
                        let rec = item.record;
                        let rec_id = rec.id.clone();
                        let rec_name = rec.name.clone();
                        let is_updating = updates.is_open_for(&rec.id);
                        let status_label = if item.overridden {
                            "Overridden by project secret"
                        } else if item.excluded {
                            "Excluded in this project"
                        } else {
                            match rec.kind {
                                factory_types::SecretKind::Env { exposure, .. } => exposure.label(),
                                _ => "",
                            }
                        };
                        // A long name is cut in its middle beside its source and expiry, which
                        // stay whole, and the buttons stay whole beside them.
                        inh_card = inh_card.child(card_divider()).child(
                            view()
                                .test_id(&format!("ps-inherited-row-{}", rec.name))
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .px(px(16.0))
                                .py(px(9.0))
                                .child(
                                    view()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .gap(px(2.0))
                                        .child(
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    text(rec.name.clone())
                                                        .test_id(&format!(
                                                            "ps-inherited-name-{}",
                                                            rec.name
                                                        ))
                                                        .shrink_and_truncate_middle()
                                                        .app_class("font-mono")
                                                        .text_size(px(12.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(if item.excluded {
                                                            palette::text_muted()
                                                        } else {
                                                            palette::text_primary()
                                                        }),
                                                )
                                                .child(
                                                    text(rec.source.badge_label())
                                                        .flex_shrink_0()
                                                        .text_size(px(10.5))
                                                        .text_color(palette::text_muted()),
                                                )
                                                .child(
                                                    factory_ui_common::secrets::expiry_note(&rec)
                                                        .map(|note| note.flex_shrink_0())
                                                        .unwrap_or_else(view),
                                                ),
                                        )
                                        .child(
                                            text(status_label)
                                                .text_size(px(11.0))
                                                .text_color(palette::text_muted()),
                                        ),
                                )
                                .child(
                                    view()
                                        .test_id(&format!("ps-inherited-actions-{}", rec.name))
                                        .flex_shrink_0()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(secondary_button(
                                            "ps-inherited-override",
                                            "Override",
                                            move || {
                                                draft_key.set(rec_name.clone());
                                                draft_value.set(String::new());
                                                draft_secret.set(true);
                                                add_var_open.set(true);
                                            },
                                        ))
                                        .child(secondary_button(
                                            "ps-inherited-exclude",
                                            if item.excluded {
                                                "Re-include"
                                            } else {
                                                "Exclude"
                                            },
                                            move || store::toggle_project_exclude_app_secret(&rec_id),
                                        ))
                                        .child(update_secret_button(
                                            &format!("ps-inherited-update-{}", rec.name),
                                            &rec,
                                            updates,
                                        )),
                                ),
                        );
                        if is_updating {
                            inh_card = inh_card.child(
                                view().px(px(16.0)).pb(px(10.0)).child(update_secret_form(
                                    "ps-inherited-update",
                                    &rec,
                                    updates,
                                    Some("It's an app secret: every project it's shared with gets the new value."),
                                )),
                            );
                        }
                    }
                    body = body.child(inh_card);
                }

                // Needed by MCP servers
                if !needed_mcp.is_empty() {
                    let mut mcp_card =
                        grouped_card("Needed by MCP Servers").test_id("ps-env-mcp-needed-card");
                    for item in needed_mcp {
                        let var_name = item.name.clone();
                        let servers_list = item.servers.join(", ");
                        let mut switch_id = None;
                        let (status_text, status_color, can_add) = match item.status {
                            store::NeededMcpVarStatus::ProjectSecret {
                                source_label,
                                needs_value,
                            } => (
                                if needs_value {
                                    format!("Project secret ({source_label}) · Needs value")
                                } else {
                                    format!("Project secret ({source_label})")
                                },
                                if needs_value {
                                    palette::destructive_text()
                                } else {
                                    palette::success_text()
                                },
                                false,
                            ),
                            store::NeededMcpVarStatus::AppSecret {
                                source_label,
                                needs_value,
                            } => (
                                if needs_value {
                                    format!("Inherited app secret ({source_label}) · Needs value")
                                } else {
                                    format!("Inherited app secret ({source_label})")
                                },
                                if needs_value {
                                    palette::destructive_text()
                                } else {
                                    palette::success_text()
                                },
                                false,
                            ),
                            store::NeededMcpVarStatus::NotDeliveredSecret { secret_id } => {
                                switch_id = Some(secret_id);
                                (
                                    "Secret saved as \"MCP servers only\" · Not delivered"
                                        .to_owned(),
                                    palette::pill_warning_text(),
                                    false,
                                )
                            }
                            store::NeededMcpVarStatus::PlainVar => (
                                "Plain project variable".to_owned(),
                                palette::text_secondary(),
                                false,
                            ),
                            store::NeededMcpVarStatus::ExcludedAppSecret => (
                                "Excluded from app secrets".to_owned(),
                                palette::pill_warning_text(),
                                true,
                            ),
                            store::NeededMcpVarStatus::Missing => (
                                "Missing".to_owned(),
                                palette::destructive_text(),
                                true,
                            ),
                        };
                        // The name and the status share the room the buttons leave, each giving up
                        // room in proportion to its width: the name is cut in its middle, and the
                        // status wraps.
                        let mut row = view()
                            .test_id(&format!("ps-mcp-needed-row-{var_name}"))
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .px(px(16.0))
                            .py(px(9.0))
                            .child(
                                view()
                                    .flex_grow(1.0)
                                    .flex_shrink(1.0)
                                    .min_w(px(0.0))
                                    .gap(px(2.0))
                                    .child(
                                        text(item.name)
                                            .test_id(&format!("ps-mcp-needed-name-{var_name}"))
                                            .shrink_and_truncate_middle()
                                            .app_class("font-mono")
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette::text_primary()),
                                    )
                                    .child(
                                        text(format!("Used by: {servers_list}"))
                                            .text_size(px(11.0))
                                            .text_color(palette::text_muted()),
                                    ),
                            )
                            .child(
                                text(status_text)
                                    .test_id(&format!("ps-mcp-needed-status-{var_name}"))
                                    .shrink_and_wrap()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(status_color),
                            );
                        if let Some(id) = switch_id {
                            row = row.child(secondary_button(
                                "ps-mcp-needed-deliver",
                                "Switch to Agent and Steps",
                                move || store::switch_secret_to_agent_and_steps(&id),
                            ));
                        }
                        if can_add {
                            row = row.child(secondary_button("ps-mcp-needed-add", "Add", move || {
                                draft_key.set(var_name.clone());
                                draft_value.set(String::new());
                                draft_secret.set(true);
                                add_var_open.set(true);
                            }));
                        }
                        mcp_card = mcp_card.child(card_divider()).child(row);
                    }
                    body = body.child(mcp_card);
                }

                // Runs and chats act on the PATH toggle (BRUK-225). The .env.local one is saved, but
                // nothing reads .env.local yet.
                let dotenv = factory_flags::pending_settings();
                let mut shell_card =
                    grouped_card(if dotenv { "Shell & dotenv" } else { "Shell" });
                if dotenv {
                    shell_card = shell_card.child(card_divider()).child(toggle_row(
                        "Load .env.local from repository root",
                        "Automatically read untracked .env.local files before running workflow commands.",
                        settings.load_dotenv_local,
                        store::toggle_project_load_dotenv,
                    ));
                }
                body = body.child(
                    shell_card.child(card_divider()).child(toggle_row_with_id(
                        Some("ps-inherit-host-path".to_owned()),
                        "Inherit host PATH and toolchain shims",
                        "Give shell steps and agents your login shell's PATH, so they find Homebrew, rustup, pnpm and nvm tools. A PATH set as a project variable, or in a step's env:, still wins.",
                        settings.inherit_host_path,
                        store::toggle_project_inherit_host_path,
                    )),
                );
                body.child(settings_messages_strip())
            })),
    )
}

// --- Agents & Limits Tab ----------------------------------------------------------------

fn agents_and_limits_tab() -> impl IntoElement {
    let host_draft = signal(String::new());
    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .px(px(26.0))
            .py(px(22.0))
            .gap(px(18.0))
            .child(dynamic(move || {
                let settings = store::active_project_settings();
                let network_card = sandbox_network_card(&settings.sandbox_network, host_draft);

                let mut sandbox_picker = view()
                    .flex_row()
                    .p(px(2.5))
                    .rounded(px(8.0))
                    .bg(palette::segmented_track_bg())
                    .gap(px(2.0));
                for mode in ProjectSandboxMode::ALL {
                    let mode_val = *mode;
                    sandbox_picker = sandbox_picker.child(segment_button(
                        mode.label(),
                        settings.sandbox_mode == mode_val,
                        move || store::set_project_sandbox_mode(mode_val),
                    ));
                }

                // Saved, but runs neither bound loops by them nor ask before CI changes yet.
                let pending_settings = factory_flags::pending_settings();

                let mut concurrency_card = grouped_card("Concurrency & timeouts")
                .child(card_divider())
                .child(setting_row(
                    "Runs at once for this project",
                    "Maximum parallel workflow runs scheduled in this repository.",
                    stepper_control(
                        settings.max_concurrent_runs.to_string(),
                        "Decrease project concurrent runs",
                        "Increase project concurrent runs",
                        || store::step_project_max_concurrent_runs(-1),
                        || store::step_project_max_concurrent_runs(1),
                    ),
                ))
                .child(card_divider())
                .child(setting_row(
                    "Subagents at once",
                    "How many subagents one agent step or chat reply runs at the same time in this project; more wait their turn. Default follows Settings, and stepping below 1 goes back to it. A workflow can set its own.",
                    stepper_control(
                        match settings.max_concurrent_subagents {
                            Some(limit) => limit.to_string(),
                            None => format!(
                                "Default ({})",
                                store::preferences().general.max_concurrent_subagents
                            ),
                        },
                        "Decrease project subagents at once",
                        "Increase project subagents at once",
                        || store::step_project_max_concurrent_subagents(-1),
                        || store::step_project_max_concurrent_subagents(1),
                    ),
                ))
                .child(card_divider())
                .child(setting_row(
                    "Steps at once",
                    "How many steps of a run run at the same time in its parallel blocks' lanes in this project; more wait their turn, in the order the workflow lists them. An approval gate waiting for you doesn't count. Default follows Settings, and stepping below 1 goes back to it. A workflow can set its own.",
                    stepper_control(
                        match settings.max_parallel_steps {
                            Some(limit) => limit.to_string(),
                            None => format!(
                                "Default ({})",
                                store::preferences().general.max_parallel_steps
                            ),
                        },
                        "Decrease project steps at once",
                        "Increase project steps at once",
                        || store::step_project_max_parallel_steps(-1),
                        || store::step_project_max_parallel_steps(1),
                    ),
                ))
                .child(card_divider())
                .child(setting_row(
                    "Step timeout",
                    "Stop an agent step or chat reply once its agent and subagents have sent nothing for this long. Time spent waiting for your answer to a question doesn't count. A stopped step holds its run as Timed out, to retry the step or stop the run.",
                    stepper_control(
                        format!("{} min", settings.step_timeout_minutes),
                        "Decrease step timeout",
                        "Increase step timeout",
                        || store::step_project_step_timeout(-5),
                        || store::step_project_step_timeout(5),
                    ),
                ));
                if pending_settings {
                    concurrency_card = concurrency_card.child(card_divider()).child(setting_row(
                        "Max loop attempts per step",
                        "Retry limit for fix-until-tests-pass loops before pausing for human help.",
                        stepper_control(
                            settings.max_loop_attempts.to_string(),
                            "Decrease max loop attempts",
                            "Increase max loop attempts",
                            || store::step_project_max_loop_attempts(-1),
                            || store::step_project_max_loop_attempts(1),
                        ),
                    ));
                }

                let guardrails_card = pending_settings.then(|| {
                    grouped_card("Guardrails").child(card_divider()).child(toggle_row(
                        "Require approval before editing CI or deploy config",
                        "Prompt before agents change workflow pipelines or deployment manifests.",
                        settings.require_approval_for_ci,
                        store::toggle_project_require_approval_for_ci,
                    ))
                });

                // The runners on offer stand in for machines, which aren't ready yet.
                let machines = factory_flags::machines();
                let mut sandbox_card = grouped_card(if machines {
                    "Sandbox & runners"
                } else {
                    "Sandbox"
                })
                .child(card_divider())
                .child(setting_row(
                    "Sandbox mode",
                    "Filesystem and network scope granted to agent steps.",
                    sandbox_picker,
                ));
                if machines {
                    let mut runner_picker = view()
                        .flex_row()
                        .p(px(2.5))
                        .rounded(px(8.0))
                        .bg(palette::segmented_track_bg())
                        .gap(px(2.0));
                    for runner in ["Auto", "Mac Studio", "Linux builder"] {
                        runner_picker = runner_picker.child(segment_button(
                            runner,
                            settings.preferred_runner == runner,
                            move || store::set_project_preferred_runner(runner),
                        ));
                    }
                    sandbox_card = sandbox_card.child(card_divider()).child(setting_row(
                        "Preferred runner",
                        "Machine target used when starting runs for this project.",
                        runner_picker,
                    ));
                }

                let mut section = view()
                    .gap(px(18.0))
                    .child(section_heading(
                        "Agents & limits",
                        if pending_settings {
                            "Concurrency caps, timeouts, retry bounds, guardrails, and sandbox permissions for this project."
                        } else {
                            "Concurrency caps, timeouts, and sandbox permissions for this project."
                        },
                    ))
                    .child(concurrency_card);
                if let Some(guardrails_card) = guardrails_card {
                    section = section.child(guardrails_card);
                }
                section
                    .child(sandbox_card)
                    .child(network_card)
                    .child(settings_messages_strip())
            })),
    )
}

/// A segmented Deny / Ask me picker; `test_ids` name its Deny and Ask me buttons.
fn answer_picker(
    current: SandboxRequestAnswer,
    test_ids: [&'static str; 2],
    on_pick: impl Fn(SandboxRequestAnswer) + Copy + 'static,
) -> View {
    let mut picker = view()
        .flex_row()
        .p(px(2.5))
        .rounded(px(8.0))
        .bg(palette::segmented_track_bg())
        .gap(px(2.0));
    for (answer, test_id) in SandboxRequestAnswer::ALL.iter().copied().zip(test_ids) {
        let active = current == answer;
        picker = picker.child(
            button()
                .test_id(test_id)
                .accessibility_label(answer.label())
                .on_press(move || on_pick(answer))
                .px(px(11.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .bg(if active {
                    palette::control_bg()
                } else {
                    AdaptiveColor::TRANSPARENT
                })
                .active(|s| s.opacity(0.8))
                .child(
                    text(answer.label())
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if active {
                            palette::text_primary()
                        } else {
                            palette::text_muted()
                        }),
                ),
        );
    }
    picker
}

/// How workspace-write steps and chats answer an agent's sandbox when it asks to reach a host or
/// to run a command outside the sandbox: the trusted hosts, and whether the rest are denied or
/// asked about.
fn sandbox_network_card(
    policy: &factory_config::SandboxNetworkPolicy,
    host_draft: Signal<String>,
) -> impl IntoElement {
    let mut hosts = view().gap(px(6.0));
    if policy.trusted_hosts.is_empty() {
        hosts = hosts.child(
            text("No trusted hosts yet.")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    }
    // A host too long for its row is cut in its middle, so Remove stays whole beside it.
    for (index, host) in policy.trusted_hosts.iter().enumerate() {
        let remove = host.clone();
        hosts = hosts.child(
            view()
                .test_id(&format!("ps-trusted-host-row-{index}"))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    text(host.clone())
                        .test_id(&format!("ps-trusted-host-{index}"))
                        .shrink_and_truncate_middle()
                        .selectable(true)
                        .app_class("font-mono")
                        .text_size(px(12.5))
                        .text_color(palette::text_primary()),
                )
                .child(secondary_button(
                    "ps-trusted-host-remove",
                    "Remove",
                    move || store::remove_project_trusted_host(&remove),
                )),
        );
    }
    let add = move || {
        if store::add_project_trusted_host(&host_draft.get_untracked()) {
            host_draft.set(String::new());
        }
    };
    let trusted = view()
        .px(px(16.0))
        .py(px(12.0))
        .gap(px(8.0))
        .child(
            view()
                .gap(px(2.0))
                .child(
                    text("Trusted hosts")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text("Reached without asking when the agent's sandbox names the host it wants (Claude does). Use a name, or *.example.com for every name under it.")
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(hosts)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    input()
                        .test_id("ps-trusted-host-input")
                        .value(move || host_draft.get())
                        .on_change(move |v: &str| host_draft.set(v.to_owned()))
                        .placeholder("registry.npmjs.org")
                        .app_class("font-mono")
                        .flex_1()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::card_inset_bg())
                        .text_size(px(12.5))
                        .text_color(palette::text_primary()),
                )
                .child(secondary_button("ps-trusted-host-add", "Add", add)),
        );

    grouped_card("Network & sandbox escapes")
        .test_id("ps-network-card")
        .child(card_divider())
        .child(setting_row(
            "Other hosts",
            "When a workspace-write agent's sandbox asks to reach a host that isn't trusted below. Read-only steps and chats always deny it; full access allows everything.",
            answer_picker(
                policy.network_requests,
                ["ps-network-requests-deny", "ps-network-requests-ask"],
                store::set_project_network_requests,
            ),
        ))
        .child(card_divider())
        .child(trusted)
        .child(card_divider())
        .child(setting_row(
            "Commands outside the sandbox",
            "Applies when a workspace-write agent asks to run a command outside its command sandbox. Codex can ask for blocked network access and writes outside the workspace. Bruk treats every Antigravity command request as a sandbox escape.",
            answer_picker(
                policy.sandbox_escapes,
                ["ps-sandbox-escapes-deny", "ps-sandbox-escapes-ask"],
                store::set_project_sandbox_escapes,
            ),
        ))
        .child(card_divider())
        .child(setting_row(
            "Answer within",
            "Questions go to the Inbox for workflow runs and into the chat for chats, and only ever allow the one request. One nobody answers in time is denied.",
            stepper_control(
                format!("{} min", policy.prompt_timeout_minutes),
                "Shorten the wait for an answer",
                "Lengthen the wait for an answer",
                || store::step_project_permission_timeout(false),
                || store::step_project_permission_timeout(true),
            ),
        ))
}

// --- Shared Project Settings Primitives -------------------------------------------------

fn section_heading(title: &'static str, subtitle: impl Into<String>) -> impl IntoElement {
    view()
        .gap(px(3.0))
        .child(
            text(title)
                .text_size(px(14.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text(subtitle.into())
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
}

fn grouped_card(title: &str) -> View {
    view()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(
            view().px(px(16.0)).py(px(10.0)).child(
                text(title.to_owned())
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_secondary()),
            ),
        )
}

fn card_divider() -> impl IntoElement {
    view().h(px(1.0)).w_full().bg(palette::divider_color())
}

fn form_row_label(label: impl Into<String>) -> impl IntoElement {
    view().w(px(140.0)).flex_shrink_0().child(
        text(label.into())
            .text_size(px(13.0))
            .text_color(palette::text_muted()),
    )
}

fn static_row(label: impl Into<String>, value: String, monospace: bool) -> impl IntoElement {
    let mut val = text(value)
        .text_size(px(12.5))
        .text_color(palette::text_primary());
    if monospace {
        val = val.app_class("font-mono");
    }
    view()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(11.0))
        .child(form_row_label(label))
        .child(view().flex_1().min_w(px(0.0)).child(val))
}

fn setting_row(
    title: impl Into<String>,
    subtitle: impl Into<String>,
    control: impl IntoElement,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .px(px(16.0))
        .py(px(12.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    text(title.into())
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(subtitle.into())
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(control)
}

fn toggle_row(
    title: impl Into<String>,
    subtitle: impl Into<String>,
    checked: bool,
    on_toggle: impl Fn() + 'static,
) -> impl IntoElement {
    toggle_row_with_id(None, title, subtitle, checked, on_toggle)
}

/// [`toggle_row`] whose switch has the test id `test_id`.
fn toggle_row_with_id(
    test_id: Option<String>,
    title: impl Into<String>,
    subtitle: impl Into<String>,
    checked: bool,
    on_toggle: impl Fn() + 'static,
) -> impl IntoElement {
    let label = title.into();
    let a11y_label = label.clone();
    setting_row(
        label,
        subtitle,
        macos_switch(test_id, a11y_label, checked, on_toggle),
    )
}

fn macos_switch(
    test_id: Option<String>,
    label: String,
    checked: bool,
    on_toggle: impl Fn() + 'static,
) -> impl IntoElement {
    let switch = button();
    let switch = match test_id {
        Some(test_id) => switch.test_id(&test_id),
        None => switch,
    };
    switch
        .accessibility_label(label)
        .on_press(on_toggle)
        .w(px(38.0))
        .h(px(22.0))
        .p(px(2.0))
        .rounded_full()
        .flex_row()
        .items_center()
        .justify_start()
        .bg(if checked {
            palette::nav_active_bg()
        } else {
            palette::switch_off_bg()
        })
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .w(px(18.0))
                .h(px(18.0))
                .rounded_full()
                .bg(palette::nav_active_fg())
                .ml(if checked { px(16.0) } else { px(0.0) }),
        )
}

fn macos_checkbox(
    test_id: &'static str,
    label: impl Into<String>,
    checked: bool,
    on_toggle: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .accessibility_label(label.into())
        .on_press(on_toggle)
        .w(px(17.0))
        .h(px(17.0))
        .rounded(px(4.5))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(if checked {
            palette::nav_active_bg()
        } else {
            palette::border_color()
        })
        .bg(if checked {
            palette::nav_active_bg()
        } else {
            palette::card_inset_bg()
        })
        .active(|s| s.opacity(0.8))
        .child(when(
            move || checked,
            || icons::check(palette::nav_active_fg()),
        ))
}

fn checkbox_line(
    test_id: &'static str,
    label: &'static str,
    checked: bool,
    on_toggle: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .accessibility_label(label)
        .on_press(on_toggle)
        .w_full()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .w(px(17.0))
                .h(px(17.0))
                .rounded(px(4.5))
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(if checked {
                    palette::nav_active_bg()
                } else {
                    palette::border_color()
                })
                .bg(if checked {
                    palette::nav_active_bg()
                } else {
                    palette::card_inset_bg()
                })
                .child(when(
                    move || checked,
                    || icons::check(palette::nav_active_fg()),
                )),
        )
        .child(
            text(label)
                .text_size(px(13.0))
                .text_color(palette::text_primary()),
        )
}

fn segment_button(
    label: impl Into<String>,
    active: bool,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .on_press(on_press)
        .px(px(11.0))
        .py(px(5.0))
        .rounded(px(6.0))
        .bg(if active {
            palette::control_bg()
        } else {
            AdaptiveColor::TRANSPARENT
        })
        .active(|s| s.opacity(0.8))
        .child(
            text(label.into())
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if active {
                    palette::text_primary()
                } else {
                    palette::text_muted()
                }),
        )
}

fn stepper_control(
    value_label: String,
    dec_label: &'static str,
    inc_label: &'static str,
    on_dec: impl Fn() + 'static,
    on_inc: impl Fn() + 'static,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .h(px(28.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .overflow_hidden()
        .child(
            button()
                .accessibility_label(dec_label)
                .on_press(on_dec)
                .w(px(26.0))
                .h_full()
                .items_center()
                .justify_center()
                .border_r_1()
                .border_color(palette::divider_color())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text("−")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            view()
                .min_w(px(62.0))
                .px(px(10.0))
                .items_center()
                .justify_center()
                .child(
                    text(value_label)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .tabular_nums()
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            button()
                .accessibility_label(inc_label)
                .on_press(on_inc)
                .w(px(26.0))
                .h_full()
                .items_center()
                .justify_center()
                .border_l_1()
                .border_color(palette::divider_color())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text("+")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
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
        .px(px(12.0))
        .py(px(5.5))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .child(
            text(label)
                .text_size(px(12.5))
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
        .py(px(6.0))
        .rounded(px(7.0))
        .bg(palette::nav_active_bg())
        .active(|s| s.opacity(0.8))
        .child(
            text(label)
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::nav_active_fg()),
        )
}

fn settings_messages_strip() -> impl IntoElement {
    view()
        .gap(px(4.0))
        .child(when(
            || store::project_settings_error().is_some(),
            || {
                text(move || store::project_settings_error().unwrap_or_default())
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::destructive_text())
            },
        ))
        .child(when(
            || store::project_settings_feedback().is_some(),
            || {
                text(move || store::project_settings_feedback().unwrap_or_default())
                    .text_size(px(12.0))
                    .text_color(palette::text_muted())
            },
        ))
}
