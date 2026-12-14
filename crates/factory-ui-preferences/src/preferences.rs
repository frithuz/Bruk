//! Native macOS Preferences window (`⌘,`) with tabbed settings and provider account management.

use factory_config::{AgentAccount, AppPreferences, DefaultLandingView, PreferencesTab};
use factory_machines::{
    CoreUpdatePolicy, MachineAgentKind, MachineConnectionStatus, MachinePlatform, MachineRecord,
    SchemaCompatibility,
};
use factory_types::{
    AgentProviderId, AppearanceMode, DEFAULT_MONO_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY,
    FontPreference,
};
use nsh_base::{button, input};
use nsh_core::{
    desktop::{TitleBarOptions, TitleBarStyle, WindowAttributes, WindowKind, WindowPosition},
    element::desktop::{current_window, window},
    prelude::*,
};

use factory_store::{self as store, GeneralFlag};
use factory_ui_kit::{icons, long_text::TextInRow, palette};

use crate::agent_module_page::{AgentModulePageUi, agent_module_page, readiness};

/// Active inline editor inside the Providers detail pane.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProviderEditor {
    ConfirmRemove(AgentProviderId),
}

/// Active inline editor or disclosure panel inside the Machines detail pane.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MachinePrefsEditor {
    AddMachine,
    ChangeUser(u64),
    EditJumpHost(u64),
    ShowHostKey(u64),
    ChangeSshKey(u64),
    ChangeCoreUpdates(u64),
    ConfirmAgentSignOut(u64, MachineAgentKind),
    ChangeSessionsAtOnce(u64),
    EditProjects(u64),
    ConfirmRemove(u64),
}

/// Declarative secondary macOS window hosting application Preferences.
///
/// A normal window rather than a dialog: nsh attaches a dialog to its parent as an AppKit child
/// window, which moves whenever the main window moves (BRUK-205). Preferences gets a dialog's
/// attributes directly instead, and its parent only centres it on the main window as it opens.
pub fn preferences_window() -> impl IntoElement {
    let mut title_bar = TitleBarOptions::default();
    title_bar.style = TitleBarStyle::Hidden;
    title_bar.height = Some(px(38.0));

    let mut attrs = WindowAttributes::default();
    attrs.title_bar = Some(title_bar);
    attrs.resizable = Some(true);
    attrs.min_size = Some(Some(Size::new(px(760.0), px(620.0))));
    attrs.close_on_escape = Some(true);
    attrs.minimizable = Some(false);
    attrs.maximizable = Some(false);
    attrs.taskbar = Some(false);

    window()
        .id("preferences")
        .kind(WindowKind::Normal)
        .parent(store::MAIN_WINDOW_ID)
        .default_size(Size::new(px(860.0), px(740.0)))
        .default_position(WindowPosition::ParentCenter)
        .title(move || store::window_title(store::preferences_tab().label()))
        .attributes(attrs)
        .open(store::preferences_open)
        .on_open_change(|change| {
            if !change.open {
                store::close_font_picker();
                store::close_preferences();
            }
        })
        .content(preferences_surface)
}

fn preferences_surface() -> impl IntoElement {
    store::set_preferences_focused(true);
    current_window().on_focus_change(store::set_preferences_focused);

    view()
        .test_id("prefs-surface")
        .flex_1()
        .min_h(px(0.0))
        .bg(palette::canvas_bg())
        .text_color(palette::text_primary())
        .child(preferences_header())
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .child(when(
                    || store::preferences_tab() == PreferencesTab::General,
                    general_tab,
                ))
                .child(when(
                    || store::preferences_tab() == PreferencesTab::Appearance,
                    appearance_tab,
                ))
                .child(when(
                    || store::preferences_tab() == PreferencesTab::Providers,
                    providers_tab,
                ))
                .child(when(
                    || store::preferences_tab() == PreferencesTab::Machines,
                    machines_tab,
                ))
                .child(when(
                    || store::preferences_tab() == PreferencesTab::Modules,
                    crate::modules_tab::modules_tab,
                ))
                .child(when(
                    || store::preferences_tab() == PreferencesTab::Secrets,
                    factory_ui_common::secrets::preferences_secrets_tab,
                ))
                .child(when(
                    || store::preferences_tab() == PreferencesTab::Advanced,
                    advanced_tab,
                )),
        )
}

// --- Header & Toolbar Tabs --------------------------------------------------------------

fn preferences_header() -> impl IntoElement {
    let mut tab_strip = view()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(4.0))
        .pb(px(10.0))
        .window_drag(false);

    for tab in PreferencesTab::available() {
        tab_strip = tab_strip.child(toolbar_tab_button(tab));
    }

    view()
        .flex_shrink_0()
        .bg(palette::header_bg())
        .border_b_1()
        .border_color(palette::border_color())
        .window_drag(true)
        .child(
            view().h(px(36.0)).items_center().justify_center().child(
                text(move || store::preferences_tab().label().to_owned())
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
            ),
        )
        .child(tab_strip)
}

fn toolbar_tab_button(tab: PreferencesTab) -> impl IntoElement {
    let is_active = move || store::preferences_tab() == tab;
    let tint = move || {
        if is_active() {
            palette::nav_active_bg()
        } else {
            palette::text_secondary()
        }
    };

    let test_id = match tab {
        PreferencesTab::General => "prefs-tab-general",
        PreferencesTab::Appearance => "prefs-tab-appearance",
        PreferencesTab::Providers => "prefs-tab-providers",
        PreferencesTab::Machines => "prefs-tab-machines",
        PreferencesTab::Modules => "prefs-tab-modules",
        PreferencesTab::Secrets => "prefs-tab-secrets",
        PreferencesTab::Advanced => "prefs-tab-advanced",
    };

    button()
        .test_id(test_id)
        .accessibility_label(tab.label())
        .on_press(move || store::set_preferences_tab(tab))
        .min_w(px(74.0))
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(8.0))
        .items_center()
        .justify_center()
        .gap(px(4.0))
        .bg(move || {
            if is_active() {
                palette::prefs_tab_active_bg()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .active(|s| s.opacity(0.8))
        .child(tab_icon(tab, tint))
        .child(
            text(tab.label())
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if is_active() {
                        palette::nav_active_bg()
                    } else {
                        palette::text_muted()
                    }
                }),
        )
}

fn tab_icon(tab: PreferencesTab, color: impl IntoReactive<AdaptiveColor> + 'static) -> AnyElement {
    match tab {
        PreferencesTab::General => icons::settings_gear(20.0, color).into_element(),
        PreferencesTab::Appearance => icons::appearance(color).into_element(),
        PreferencesTab::Providers => icons::providers(color).into_element(),
        PreferencesTab::Machines => icons::machines_toolbar(color).into_element(),
        PreferencesTab::Modules => icons::modules(color).into_element(),
        PreferencesTab::Secrets => icons::secrets(color).into_element(),
        PreferencesTab::Advanced => icons::advanced(color).into_element(),
    }
}

// --- Providers Tab (matching 17 Preferences.png) ----------------------------------------

fn providers_tab() -> impl IntoElement {
    let active_editor: Signal<Option<ProviderEditor>> = signal(None);
    let add_menu_open = signal(false);
    let module_ui = AgentModulePageUi::new();

    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .p(px(22.0))
            .gap(px(18.0))
            .child(
                view()
                    .flex_row()
                    .items_start()
                    .gap(px(18.0))
                    .child(providers_left_rail(active_editor, add_menu_open))
                    .child(providers_detail_column(active_editor, module_ui)),
            )
            .child(
                text(|| agents_footer(&store::offered_agents()))
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
            ),
    )
}

fn providers_left_rail(
    active_editor: Signal<Option<ProviderEditor>>,
    add_menu_open: Signal<bool>,
) -> impl IntoElement {
    let rows = computed(agent_rows);
    let listed = computed(move || rows.with(|rows| !rows.is_empty()));
    view()
        .test_id("prefs-providers-rail")
        .w(px(236.0))
        .flex_shrink_0()
        .gap(px(10.0))
        .child(dynamic(move || {
            let card = view()
                .rounded(px(10.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_bg())
                .p(px(10.0))
                .gap(px(10.0));

            if !listed.get() {
                return card
                    .child(
                        text("No agents yet")
                            .test_id("prefs-agents-empty")
                            .px(px(6.0))
                            .pt(px(4.0))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_primary()),
                    )
                    .child(
                        text(match agent_names(&store::offered_agents(), "or") {
                            Some(names) => format!("Add {names} with Add Account."),
                            None => NO_AGENT_MODULE_ON.to_owned(),
                        })
                        .px(px(6.0))
                        .pb(px(4.0))
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                    );
            }
            // A row per agent, kept while the agent stays listed: what a check finds or a
            // selection changes updates its row in place.
            card.child(each(
                move || rows.get(),
                |row: &AgentRow| row.id.clone(),
                move |row, _| {
                    [
                        provider_group_header(&row.get_untracked().provider).into_element(),
                        provider_list_row(row, active_editor, add_menu_open).into_element(),
                    ]
                },
            ))
        }))
        .child(
            view()
                .items_start()
                .gap(px(6.0))
                .child(
                    button()
                        .accessibility_label("Add Account")
                        .on_press(move || add_menu_open.update(|open| *open = !*open))
                        .px(px(11.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .active(|s| s.opacity(0.8))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    text("Add Account")
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_primary()),
                                )
                                .child(icons::caret_down(palette::text_secondary())),
                        ),
                )
                .child(when(
                    move || add_menu_open.get(),
                    move || {
                        dynamic(move || {
                            let prefs = store::preferences();
                            let mut menu = view()
                                .w_full()
                                .rounded(px(9.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::card_bg())
                                .p(px(4.0))
                                .gap(px(2.0));
                            let offered = store::offered_agents();
                            if offered.is_empty() {
                                menu = menu.child(
                                    text(NO_AGENT_MODULE_ON)
                                        .px(px(9.0))
                                        .py(px(6.0))
                                        .text_size(px(12.0))
                                        .text_color(palette::text_muted()),
                                );
                            }
                            for provider in offered {
                                let added = prefs.agent_account_for(&provider).is_some();
                                let label = if added {
                                    format!("Show {}", store::agent_label(&provider))
                                } else {
                                    format!("Add {}", store::agent_label(&provider))
                                };
                                menu = menu.child(menu_option_button(label, move || {
                                    add_menu_open.set(false);
                                    active_editor.set(None);
                                    if added {
                                        store::select_provider(provider.as_str().to_owned());
                                    } else {
                                        store::add_agent_account(&provider);
                                    }
                                }));
                            }
                            menu
                        })
                    },
                )),
        )
}

/// What Settings › Providers says when every agent module is turned off, leaving no agent to add.
const NO_AGENT_MODULE_ON: &str =
    "Turn on an agent module in Settings \u{203a} Modules to add its agent.";

/// The added agents Settings › Providers lists, in the order they were added: not those whose
/// module is turned off, which stay added for when it's on again.
fn listed_agent_accounts(prefs: &AppPreferences) -> Vec<&AgentAccount> {
    prefs
        .agent_accounts()
        .into_iter()
        .filter(|account| !store::agent_turned_off(&account.provider))
        .collect()
}

/// An agent in Settings › Providers' left rail, as its row shows it.
#[derive(Debug, Clone, PartialEq)]
struct AgentRow {
    id: String,
    provider: AgentProviderId,
    title: String,
    subtitle: String,
    selected: bool,
}

/// The rows of Settings › Providers' left rail: the listed agents, the one whose page shows
/// selected.
fn agent_rows() -> Vec<AgentRow> {
    let prefs = store::preferences();
    let accounts = listed_agent_accounts(&prefs);
    let selected = shown_agent_id(&accounts, &store::selected_provider_id());
    accounts
        .into_iter()
        .map(|account| AgentRow {
            id: account.id.clone(),
            provider: account.provider.clone(),
            title: account.display_name.clone(),
            subtitle: prefs.agent_list_subtitle(account),
            selected: account.id == selected,
        })
        .collect()
}

/// The provider of the listed agent whose page shows (see [`shown_agent_id`]), if any.
fn shown_agent() -> Option<AgentProviderId> {
    let prefs = store::preferences();
    let accounts = listed_agent_accounts(&prefs);
    let shown = shown_agent_id(&accounts, &store::selected_provider_id());
    accounts
        .into_iter()
        .find(|account| account.id == shown)
        .map(|account| account.provider.clone())
}

/// The id of the listed agent whose page shows: the one selected, or the first when that one
/// isn't listed. Empty when none is.
fn shown_agent_id(accounts: &[&AgentAccount], selected: &str) -> String {
    accounts
        .iter()
        .find(|account| account.id == selected)
        .or_else(|| accounts.first())
        .map(|account| account.id.clone())
        .unwrap_or_default()
}

/// `agents`' names as a list ending in `conjunction`: `Claude, Codex or Antigravity`. `None`
/// for no agents.
fn agent_names(agents: &[AgentProviderId], conjunction: &str) -> Option<String> {
    let names: Vec<String> = agents.iter().map(store::agent_label).collect();
    let (last, rest) = names.split_last()?;
    Some(if rest.is_empty() {
        last.clone()
    } else {
        format!("{} {conjunction} {last}", rest.join(", "))
    })
}

/// The note under Settings › Providers: the agents on offer, which Bruk runs through their modules.
fn agents_footer(offered: &[AgentProviderId]) -> String {
    match agent_names(offered, "and") {
        Some(names) => format!(
            "Bruk runs {names} through its agent modules, installing and updating each agent itself."
        ),
        None => "Bruk runs agents through its agent modules, which are all turned off.".to_owned(),
    }
}

/// An agent's name over its row in the list, which follows its module naming it while the row
/// stays. A long name is cut with an ellipsis, so "· one account" stays whole beside it.
fn provider_group_header(kind: &AgentProviderId) -> impl IntoElement {
    let name = {
        let kind = kind.clone();
        move || store::agent_label(&kind)
    };
    view()
        .test_id(&format!("prefs-provider-group-{}", kind.as_str()))
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .px(px(4.0))
        .child(
            text(name)
                .test_id(&format!("prefs-provider-group-{}-name", kind.as_str()))
                .shrink_and_truncate()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text("· one account")
                .flex_shrink_0()
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
}

fn provider_list_row(
    row: ReadSignal<AgentRow>,
    active_editor: Signal<Option<ProviderEditor>>,
    add_menu_open: Signal<bool>,
) -> impl IntoElement {
    let AgentRow {
        id,
        provider,
        title,
        ..
    } = row.get_untracked();
    let badge_id = format!("prefs-provider-row-{}-badge", provider.as_str());
    let selected = move || row.with(|row| row.selected);
    let title_color = move || {
        if selected() {
            palette::nav_active_fg()
        } else {
            palette::text_primary()
        }
    };

    button()
        .accessibility_label(title)
        .on_press(move || {
            add_menu_open.set(false);
            active_editor.set(None);
            store::select_provider(id.clone());
        })
        .w_full()
        .rounded(px(8.0))
        .px(px(8.0))
        .py(px(7.0))
        .bg(move || {
            if selected() {
                palette::nav_active_bg()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .hover(move |s| {
            s.bg(move || {
                if selected() {
                    palette::nav_active_bg()
                } else {
                    palette::sidebar_hover_bg()
                }
            })
        })
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .child(
                    view()
                        .test_id(&badge_id)
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded(px(7.0))
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .bg(move || {
                            if selected() {
                                palette::provider_badge_selected_bg()
                            } else {
                                palette::provider_badge_bg()
                            }
                        })
                        .child(
                            text(move || store::agent_badge(&provider))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(title_color),
                        ),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(1.5))
                        .child(
                            text(move || row.with(|row| row.title.clone()))
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(title_color),
                        )
                        .child(
                            text(move || row.with(|row| row.subtitle.clone()))
                                .text_size(px(11.5))
                                .text_color(move || {
                                    if selected() {
                                        AdaptiveColor::new(rgba(0xFFFFFFD9), rgba(0xFFFFFFD9))
                                    } else {
                                        palette::text_muted()
                                    }
                                }),
                        ),
                ),
        )
}

fn menu_option_button(label: String, on_press: impl Fn() + 'static) -> impl IntoElement {
    button()
        .on_press(on_press)
        .w_full()
        .px(px(9.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .items_start()
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .active(|s| s.opacity(0.8))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

fn providers_detail_column(
    active_editor: Signal<Option<ProviderEditor>>,
    module_ui: AgentModulePageUi,
) -> impl IntoElement {
    // Drawn again only when another agent's page shows: what a check finds or a setting saved
    // changes in Preferences updates the parts of the page that show it.
    let shown = computed(shown_agent);
    view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(14.0))
        .child(dynamic(move || match shown.get() {
            Some(provider) => agent_detail_pane(provider, active_editor, module_ui),
            None => agents_empty_pane().into_element(),
        }))
}

/// What the detail column shows before any agent is added.
fn agents_empty_pane() -> impl IntoElement {
    grouped_card("Agents")
        .child(card_divider())
        .child(
            view()
                .px(px(16.0))
                .py(px(14.0))
                .gap(px(6.0))
                .child(
                    text("Add an agent to run workflow steps and chats.")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(|| match agent_names(&store::offered_agents(), "or") {
                        Some(names) => format!(
                            "Choose Add Account, then {names}. Bruk installs the agent and signs it in from its page here."
                        ),
                        None => NO_AGENT_MODULE_ON.to_owned(),
                    })
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
                ),
        )
}

/// An agent's page: what its module reports (see [`crate::agent_module_page`]), the projects that
/// use it, and a way to take it off the list.
fn agent_detail_pane(
    provider: AgentProviderId,
    active_editor: Signal<Option<ProviderEditor>>,
    module_ui: AgentModulePageUi,
) -> AnyElement {
    let used_by = computed({
        let provider = provider.clone();
        move || {
            store::preferences()
                .agent_account_for(&provider)
                .map(|account| account.used_by_projects.clone())
                .unwrap_or_default()
        }
    });
    let confirming_remove = computed({
        let provider = provider.clone();
        move || active_editor.get() == Some(ProviderEditor::ConfirmRemove(provider.clone()))
    });
    view()
        .gap(px(14.0))
        .child(module_detail_header(&provider))
        .child(agent_module_page(provider.clone(), module_ui))
        .child(
            grouped_card("Used by")
                .child(card_divider())
                .child(dynamic(move || {
                    let projects = used_by.get();
                    let shown = if projects.is_empty() {
                        "None".to_owned()
                    } else {
                        projects.join(" · ")
                    };
                    static_row("Projects", shown, false)
                })),
        )
        .child(preferences_error_banner())
        .child(dynamic(move || {
            if confirming_remove.get() {
                confirm_remove_agent(&provider, active_editor).into_element()
            } else {
                remove_agent_button(&provider, active_editor).into_element()
            }
        }))
        .child(preferences_feedback_caption())
        .into_element()
}

/// Remove..., which asks first.
fn remove_agent_button(
    provider: &AgentProviderId,
    active_editor: Signal<Option<ProviderEditor>>,
) -> impl IntoElement {
    view().flex_row().items_center().child(
        button()
            .test_id(&format!("prefs-{}-remove", provider.as_str()))
            .on_press({
                let provider = provider.clone();
                move || {
                    store::clear_preferences_messages();
                    active_editor.set(Some(ProviderEditor::ConfirmRemove(provider.clone())));
                }
            })
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .active(|s| s.opacity(0.8))
            .child(
                text("Remove...")
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::destructive_text()),
            ),
    )
}

/// Asks whether to remove the agent, saying what removing it deletes, as its module says it
/// (Claude's API key).
fn confirm_remove_agent(
    provider: &AgentProviderId,
    active_editor: Signal<Option<ProviderEditor>>,
) -> impl IntoElement {
    let provider_slug = provider.as_str();
    let removal_note = {
        let provider = provider.clone();
        computed(move || {
            store::agent_module_page(&provider)
                .descriptor
                .map(|descriptor| descriptor.removal_note)
                .filter(|note| !note.trim().is_empty())
        })
    };
    let question = view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(4.0))
        .child(
            text({
                let provider = provider.clone();
                move || format!("Remove {} from Bruk?", store::agent_label(&provider))
            })
            .text_size(px(12.5))
            .text_color(palette::text_primary()),
        )
        .child(dynamic(move || {
            removal_note.get().map(|note| {
                text(note)
                    .text_size(px(12.0))
                    .text_color(palette::text_muted())
            })
        }));
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .p(px(12.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::destructive_text())
        .bg(palette::card_bg())
        .child(question)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(secondary_button("Cancel", move || {
                    active_editor.set(None);
                }))
                .child(
                    button()
                        .test_id(&format!("prefs-{provider_slug}-confirm-remove"))
                        .on_press({
                            let provider = provider.clone();
                            move || {
                                store::remove_agent_account(&provider);
                                active_editor.set(None);
                            }
                        })
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .bg(palette::destructive_text())
                        .active(|s| s.opacity(0.8))
                        .child(
                            text("Remove")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                ),
        )
}

/// The agent's name and what it is, whether it's ready, and Check Again. Each is drawn again only
/// when it changes, and Check Again stays the same button while it says it's checking, so a check
/// landing doesn't swap it out from under a press.
fn module_detail_header(provider: &AgentProviderId) -> impl IntoElement {
    let about = {
        let provider = provider.clone();
        computed(move || {
            let page = store::agent_module_page(&provider);
            let description = page
                .descriptor
                .as_ref()
                .map(|descriptor| descriptor.description.clone())
                .filter(|description| !description.is_empty())
                .unwrap_or_else(|| "Runs through its agent module.".to_owned());
            (page.name(&provider), description)
        })
    };
    let state = {
        let provider = provider.clone();
        computed(move || readiness(&store::agent_module_page(&provider)))
    };
    let checking = {
        let provider = provider.clone();
        computed(move || store::agent_module_page(&provider).checking_status)
    };
    let readiness_provider = provider.clone();
    view()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(detail_badge(provider))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(dynamic(move || {
                    let (name, description) = about.get();
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(1.5))
                        .child(
                            text(name)
                                .text_size(px(15.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(description)
                                .text_size(px(12.0))
                                .text_color(palette::text_muted()),
                        )
                }))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(dynamic(move || {
                            let (state, ready) = state.get();
                            module_readiness(&readiness_provider, state, ready).into_element()
                        }))
                        .child(
                            secondary_button(
                                move || {
                                    if checking.get() {
                                        "Checking\u{2026}"
                                    } else {
                                        "Check Again"
                                    }
                                },
                                {
                                    let provider = provider.clone();
                                    move || store::check_agent_module_status(&provider)
                                },
                            )
                            .test_id(&format!("prefs-{}-module-check", provider.as_str())),
                        ),
                ),
        )
}

/// Whether a module-backed agent is ready, beside its name.
fn module_readiness(provider: &AgentProviderId, state: String, ready: bool) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .test_id(&format!("prefs-{}-module-readiness", provider.as_str()))
        .child(when(
            move || ready,
            || icons::check(palette::success_text()),
        ))
        .child(
            text(state)
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if ready {
                    palette::success_text()
                } else {
                    palette::text_muted()
                }),
        )
}

/// The agent's badge beside its name at the top of its page.
fn detail_badge(provider: &AgentProviderId) -> impl IntoElement {
    let badge = {
        let provider = provider.clone();
        move || store::agent_badge(&provider)
    };
    view()
        .test_id(&format!("prefs-{}-detail-badge", provider.as_str()))
        .w(px(36.0))
        .h(px(36.0))
        .rounded(px(8.0))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .bg(palette::provider_badge_bg())
        .child(
            text(badge)
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_secondary()),
        )
}

fn inline_single_field_editor(
    value: Signal<String>,
    placeholder: &'static str,
    monospace: bool,
    save_label: &'static str,
    on_save: impl Fn() + Clone + 'static,
    on_cancel: impl Fn() + 'static,
) -> impl IntoElement {
    let on_submit = on_save.clone();
    let mut field = input()
        .test_id("prefs-inline-input")
        .value(move || value.get())
        .on_change(move |v: &str| value.set(v.to_owned()))
        .on_submit(move |_: &str| on_submit())
        .placeholder(placeholder)
        .flex_1()
        .px(px(10.0))
        .py(px(6.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .rounded(px(7.0))
        .text_color(palette::text_primary());
    if monospace {
        field = field.app_class("font-mono");
    }

    view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .pt(px(2.0))
        .child(field)
        .child(secondary_button("Cancel", on_cancel))
        .child(primary_button(save_label, on_save))
}

// --- General Tab ------------------------------------------------------------------------

fn general_tab() -> impl IntoElement {
    let projects_dir_draft = signal(store::default_projects_dir_display());
    let apply_projects_dir = move |value: &str| {
        store::set_default_projects_dir(value);
        projects_dir_draft.set(store::default_projects_dir_display());
    };

    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .p(px(22.0))
            .gap(px(16.0))
            .child(dynamic(move || {
                let prefs = store::preferences().general;
                let mut landing_picker = view()
                    .flex_row()
                    .items_center()
                    .p(px(2.5))
                    .rounded(px(8.0))
                    .bg(palette::segmented_track_bg())
                    .gap(px(2.0));
                for option in DefaultLandingView::available() {
                    let active = prefs.default_landing_view == option;
                    let target = option;
                    landing_picker = landing_picker.child(segment_button(
                        option.label(),
                        active,
                        move || store::set_default_landing_view(target),
                    ));
                }

                view()
                    .gap(px(16.0))
                    .child(
                        grouped_card("Startup & Workspace")
                            .child(card_divider())
                            .child(setting_row(
                                "Default landing view",
                                "Screen shown when Bruk opens.",
                                landing_picker,
                            ))
                            .child(card_divider())
                            .child(setting_row(
                                "Default projects directory",
                                "Where Bruk clones or creates new projects. Clear it to use projects/ in your Bruk folder.",
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        input()
                                            .test_id("prefs-default-projects-dir")
                                            .value(move || projects_dir_draft.get())
                                            .on_change(move |v: &str| {
                                                projects_dir_draft.set(v.to_owned())
                                            })
                                            .on_submit(move |v: &str| apply_projects_dir(v))
                                            .placeholder("~/Bruk/projects")
                                            .w(px(240.0))
                                            .app_class("font-mono")
                                            .px(px(9.0))
                                            .py(px(6.0))
                                            .border_1()
                                            .border_color(palette::border_color())
                                            .bg(palette::card_inset_bg())
                                            .rounded(px(7.0))
                                            .text_color(palette::text_primary()),
                                    )
                                    .child(secondary_button("Apply", move || {
                                        apply_projects_dir(&projects_dir_draft.get_untracked());
                                    })),
                            )),
                    )
                    .child(
                        grouped_card("Notifications & Safety")
                            .child(card_divider())
                            .child(toggle_row(
                                "Notify on human approval gates",
                                "Send a macOS notification when a workflow pauses for review.",
                                prefs.notify_on_human_gate,
                                || store::toggle_general_flag(GeneralFlag::NotifyHumanGate),
                            ))
                            .child(card_divider())
                            .child(toggle_row(
                                "Notify when a run fails",
                                "Alert immediately if a build, test, or agent step exits with an error.",
                                prefs.notify_on_run_failure,
                                || store::toggle_general_flag(GeneralFlag::NotifyRunFailure),
                            ))
                            .child(card_divider())
                            .child(toggle_row(
                                "Confirm before cancelling active runs",
                                "Prompt before terminating in-progress agent steps.",
                                prefs.confirm_before_cancel,
                                || store::toggle_general_flag(GeneralFlag::ConfirmBeforeCancel),
                            )),
                    )
                    .child(
                        grouped_card("Subagents")
                            .child(card_divider())
                            .child(setting_row(
                                "Subagents at once",
                                "How many subagents one agent step or chat reply runs at the same time. More wait their turn. A project or workflow can set its own.",
                                stepper_control(
                                    prefs.max_concurrent_subagents.to_string(),
                                    "Decrease subagents at once",
                                    "Increase subagents at once",
                                    || store::step_max_concurrent_subagents(-1),
                                    || store::step_max_concurrent_subagents(1),
                                ),
                            )),
                    )
                    .child(
                        grouped_card("Workflow runs")
                            .child(card_divider())
                            .child(setting_row(
                                "Steps at once",
                                "How many steps of a run run at the same time in its parallel blocks' lanes. More wait their turn, in the order the workflow lists them; an approval gate waiting for you doesn't count. A project or workflow can set its own.",
                                stepper_control(
                                    prefs.max_parallel_steps.to_string(),
                                    "Decrease steps at once",
                                    "Increase steps at once",
                                    || store::step_max_parallel_steps(-1),
                                    || store::step_max_parallel_steps(1),
                                ),
                            )),
                    )
                    .child(software_updates_card(prefs.auto_check_updates))
            })),
    )
}

fn software_updates_card(auto_check_updates: bool) -> impl IntoElement {
    use factory_updater::{UpdaterState, format_bytes};

    let current_version = store::current_app_version();
    if !factory_updater::updates_enabled() {
        return grouped_card("Updates")
            .child(card_divider())
            .child(setting_row(
                format!("Bruk Dev v{current_version}"),
                factory_updater::DEV_BUILD_REASON,
                view(),
            ));
    }
    let update_state = store::updater_state();

    let subtitle = match &update_state {
        UpdaterState::Idle => "Check GitHub Releases for newer versions of Bruk.".to_owned(),
        UpdaterState::Checking => "Checking GitHub Releases for updates…".to_owned(),
        UpdaterState::UpToDate { current_version } => {
            format!("Bruk v{current_version} is the latest version.")
        }
        UpdaterState::Available(update) => match &update.install_blocked_reason {
            Some(reason) => format!("Bruk v{} is available. {reason}", update.version),
            None => format!("Bruk v{} is available.", update.version),
        },
        UpdaterState::Downloading {
            update,
            received,
            total,
        } => match (total, update_state.download_percent()) {
            (Some(total), Some(pct)) => format!(
                "Downloading v{} — {} / {} ({pct}%)",
                update.version,
                format_bytes(*received),
                format_bytes(*total)
            ),
            _ => format!(
                "Downloading v{} — {}",
                update.version,
                format_bytes(*received)
            ),
        },
        UpdaterState::ReadyToRestart { version, .. } => {
            format!("Bruk v{version} is downloaded and ready to install.")
        }
        UpdaterState::Installing { version } => format!("Installing Bruk v{version}…"),
        UpdaterState::StagedOnQuit { version } => {
            format!("Bruk v{version} will be installed automatically when you quit.")
        }
        UpdaterState::Unavailable(reason) => reason.clone(),
        UpdaterState::Error(err) => err.clone(),
    };

    let notes_preview = match &update_state {
        UpdaterState::Available(update) => update.notes.clone(),
        UpdaterState::ReadyToRestart { notes, .. } => notes.clone(),
        _ => None,
    };

    let controls: AnyElement = match &update_state {
        UpdaterState::Checking
        | UpdaterState::Downloading { .. }
        | UpdaterState::Installing { .. } => secondary_button("Working…", || {})
            .disabled(true)
            .into_element(),
        UpdaterState::Available(update) if update.can_install => view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(primary_button(
                "Download Update",
                store::download_available_update,
            ))
            .into_element(),
        UpdaterState::Available(_) => view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(primary_button(
                "Download Manually",
                store::open_update_download_url,
            ))
            .into_element(),
        UpdaterState::ReadyToRestart { .. } => view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(secondary_button(
                "Install on Quit",
                store::stage_update_for_quit,
            ))
            .child(primary_button(
                "Restart to Update",
                store::install_and_restart_update,
            ))
            .into_element(),
        UpdaterState::StagedOnQuit { .. } => {
            secondary_button("Restart Now", store::restart_for_staged_update).into_element()
        }
        UpdaterState::Idle
        | UpdaterState::UpToDate { .. }
        | UpdaterState::Unavailable(_)
        | UpdaterState::Error(_) => secondary_button("Check for Updates", store::check_for_updates)
            .test_id("prefs-check-for-updates")
            .into_element(),
    };

    let mut card = grouped_card("Updates")
        .child(card_divider())
        .child(setting_row(
            format!("Bruk v{current_version}"),
            subtitle,
            controls,
        ));

    if let Some(notes) = notes_preview.filter(|n| !n.trim().is_empty()) {
        card = card.child(card_divider()).child(
            view()
                .px(px(14.0))
                .py(px(10.0))
                .gap(px(4.0))
                .child(
                    text("Release Notes")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_secondary()),
                )
                .child(
                    text(notes.trim().to_owned())
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        );
    }

    card.child(card_divider()).child(toggle_row(
        "Automatically check for updates",
        "Periodically check GitHub Releases for new Bruk versions.",
        auto_check_updates,
        || store::toggle_general_flag(GeneralFlag::AutoCheckUpdates),
    ))
}

// --- Appearance Tab ---------------------------------------------------------------------

fn appearance_tab() -> impl IntoElement {
    let initial = store::preferences().appearance;
    let ui_font_draft = signal(
        initial
            .ui_font
            .custom_family()
            .unwrap_or_default()
            .to_owned(),
    );
    let mono_font_draft = signal(
        initial
            .mono_font
            .custom_family()
            .unwrap_or_default()
            .to_owned(),
    );

    // Keep the custom family input fields synchronized when a font is chosen in the macOS Fonts panel
    // or when preferences are reset.
    effect(move || {
        let appearance = store::preferences().appearance;
        let next_ui = appearance
            .ui_font
            .custom_family()
            .unwrap_or_default()
            .to_owned();
        if ui_font_draft.get_untracked() != next_ui {
            ui_font_draft.set(next_ui);
        }
        let next_mono = appearance
            .mono_font
            .custom_family()
            .unwrap_or_default()
            .to_owned();
        if mono_font_draft.get_untracked() != next_mono {
            mono_font_draft.set(next_mono);
        }
    });

    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .p(px(22.0))
            .gap(px(16.0))
            .child(dynamic(move || {
                let prefs = store::preferences().appearance;

                let mut mode_picker = view()
                    .flex_row()
                    .items_center()
                    .p(px(2.5))
                    .rounded(px(8.0))
                    .bg(palette::segmented_track_bg())
                    .gap(px(2.0));
                for mode in AppearanceMode::ALL {
                    let active = prefs.mode == *mode;
                    let target = *mode;
                    mode_picker =
                        mode_picker.child(segment_button(mode.label(), active, move || {
                            store::set_appearance_mode(target)
                        }));
                }

                let mut size_picker = view()
                    .flex_row()
                    .items_center()
                    .p(px(2.5))
                    .rounded(px(8.0))
                    .bg(palette::segmented_track_bg())
                    .gap(px(2.0));
                for pt in [11u8, 12, 13, 14] {
                    let active = prefs.monospace_font_size == pt;
                    size_picker =
                        size_picker.child(segment_button(format!("{pt} pt"), active, move || {
                            store::set_monospace_font_size(pt)
                        }));
                }

                let ui_font_picker = font_preference_picker(
                    &prefs.ui_font,
                    (
                        "prefs-ui-font-default",
                        "prefs-ui-font-system",
                        "prefs-ui-font-custom",
                        "prefs-ui-font-choose",
                    ),
                    ui_font_draft,
                    store::set_ui_font,
                    store::open_ui_font_picker,
                );
                let mono_font_picker = font_preference_picker(
                    &prefs.mono_font,
                    (
                        "prefs-mono-font-default",
                        "prefs-mono-font-system",
                        "prefs-mono-font-custom",
                        "prefs-mono-font-choose",
                    ),
                    mono_font_draft,
                    store::set_mono_font,
                    store::open_mono_font_picker,
                );

                let mut typography_card = grouped_card("Typography")
                    .child(card_divider())
                    .child(setting_row(
                        "UI font",
                        format!(
                            "Default typeface for menus, labels, and app UI ({DEFAULT_UI_FONT_FAMILY})."
                        ),
                        ui_font_picker,
                    ));
                if matches!(prefs.ui_font, FontPreference::Custom(_)) {
                    typography_card = typography_card.child(custom_font_row(
                        "prefs-ui-font-input",
                        "prefs-ui-font-apply",
                        "e.g. Inter, Helvetica Neue",
                        false,
                        ui_font_draft,
                        store::set_ui_font,
                    ));
                }
                typography_card = typography_card.child(card_divider()).child(setting_row(
                    "Code & monospace font",
                    format!(
                        "Monospace typeface for code, logs, commands, and keys ({DEFAULT_MONO_FONT_FAMILY})."
                    ),
                    mono_font_picker,
                ));
                if matches!(prefs.mono_font, FontPreference::Custom(_)) {
                    typography_card = typography_card.child(custom_font_row(
                        "prefs-mono-font-input",
                        "prefs-mono-font-apply",
                        "e.g. JetBrains Mono, Menlo",
                        true,
                        mono_font_draft,
                        store::set_mono_font,
                    ));
                }
                typography_card = typography_card.child(card_divider()).child(setting_row(
                    "Log & code font size",
                    "Monospace size used for step logs, commands, and API keys.",
                    size_picker,
                ));

                view()
                    .gap(px(16.0))
                    .child(
                        grouped_card("Theme")
                            .child(card_divider())
                            .child(setting_row(
                                "Appearance",
                                "Match macOS Light/Dark mode or lock to a single theme.",
                                mode_picker,
                            )),
                    )
                    .child(typography_card)
                    .child(
                        grouped_card("Layout")
                            .child(card_divider())
                            .child(toggle_row(
                                "Compact navigation sidebar",
                                "Reduce row spacing in the left navigation rail.",
                                prefs.compact_sidebar,
                                store::toggle_compact_sidebar,
                            )),
                    )
            })),
    )
}

fn font_preference_picker(
    current: &FontPreference,
    (default_id, system_id, custom_id, choose_id): (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    ),
    draft: Signal<String>,
    on_select: fn(FontPreference),
    on_open_font_panel: fn(),
) -> impl IntoElement {
    let is_default = matches!(current, FontPreference::Default);
    let is_system = matches!(current, FontPreference::System);
    let is_custom = matches!(current, FontPreference::Custom(_));

    view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .p(px(2.5))
                .rounded(px(8.0))
                .bg(palette::segmented_track_bg())
                .gap(px(2.0))
                .child(
                    segment_button("Atkinson", is_default, move || {
                        on_select(FontPreference::Default)
                    })
                    .test_id(default_id),
                )
                .child(
                    segment_button("System", is_system, move || {
                        on_select(FontPreference::System)
                    })
                    .test_id(system_id),
                )
                .child(
                    segment_button("Custom", is_custom, move || {
                        on_select(FontPreference::Custom(draft.get_untracked()))
                    })
                    .test_id(custom_id),
                ),
        )
        .child(secondary_button("Choose…", on_open_font_panel).test_id(choose_id))
}

fn custom_font_row(
    input_test_id: &'static str,
    apply_test_id: &'static str,
    placeholder: &'static str,
    monospace: bool,
    draft: Signal<String>,
    on_apply: fn(FontPreference),
) -> impl IntoElement {
    let mut field = input()
        .test_id(input_test_id)
        .value(move || draft.get())
        .on_change(move |v: &str| draft.set(v.to_owned()))
        .on_submit(move |v: &str| on_apply(FontPreference::Custom(v.trim().to_owned())))
        .placeholder(placeholder)
        .flex_1()
        .px(px(10.0))
        .py(px(6.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .rounded(px(7.0))
        .text_color(palette::text_primary());
    if monospace {
        field = field.app_class("font-mono");
    }

    view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(16.0))
        .pb(px(12.0))
        .child(field)
        .child(
            secondary_button("Apply", move || {
                let value = draft.get_untracked().trim().to_owned();
                draft.set(value.clone());
                on_apply(FontPreference::Custom(value));
            })
            .test_id(apply_test_id),
        )
}

// --- Machines Tab (matching 22 PreferencesMachines.png) ---------------------------------

fn machines_tab() -> impl IntoElement {
    let active_editor: Signal<Option<MachinePrefsEditor>> = signal(None);

    // Inline editor draft signals.
    let draft_text = signal(String::new());
    let draft_add_name = signal(String::new());
    let draft_add_ipv4 = signal(String::new());
    let draft_add_port = signal("22".to_owned());
    let draft_add_user = signal("bruk".to_owned());
    let draft_add_platform = signal(MachinePlatform::Linux);

    scroll().flex_1().bg(palette::canvas_bg()).child(
        view().flex_1().p(px(22.0)).child(
            view()
                .flex_row()
                .items_start()
                .gap(px(18.0))
                .child(machines_left_rail(
                    active_editor,
                    draft_add_name,
                    draft_add_ipv4,
                    draft_add_port,
                    draft_add_user,
                    draft_add_platform,
                ))
                .child(machines_detail_column(
                    active_editor,
                    draft_text,
                    draft_add_name,
                    draft_add_ipv4,
                    draft_add_port,
                    draft_add_user,
                    draft_add_platform,
                )),
        ),
    )
}

fn machines_left_rail(
    active_editor: Signal<Option<MachinePrefsEditor>>,
    draft_add_name: Signal<String>,
    draft_add_ipv4: Signal<String>,
    draft_add_port: Signal<String>,
    draft_add_user: Signal<String>,
    draft_add_platform: Signal<MachinePlatform>,
) -> impl IntoElement {
    view().w(px(222.0)).flex_shrink_0().child(dynamic(move || {
        let fleet = store::machines_fleet();
        let selected_id = store::selected_prefs_machine_id();
        let adding = active_editor.get() == Some(MachinePrefsEditor::AddMachine);

        let mut card = view()
            .rounded(px(10.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_bg())
            .p(px(8.0))
            .gap(px(3.0));

        if fleet.machines.is_empty() {
            card = card.child(
                text("No machines configured")
                    .px(px(6.0))
                    .py(px(6.0))
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
            );
        } else {
            for machine in &fleet.machines {
                let is_selected = !adding && selected_id == Some(machine.id);
                card = card.child(machine_prefs_list_row(machine, is_selected, active_editor));
            }
        }

        card = card.child(
            view()
                .pt(px(8.0))
                .px(px(4.0))
                .pb(px(2.0))
                .items_start()
                .child(secondary_button_id(
                    "prefs-machine-add",
                    "Add Machine...",
                    move || {
                        store::clear_preferences_messages();
                        draft_add_name.set(String::new());
                        draft_add_ipv4.set(String::new());
                        draft_add_port.set("22".to_owned());
                        draft_add_user.set("bruk".to_owned());
                        draft_add_platform.set(MachinePlatform::Linux);
                        active_editor.set(Some(MachinePrefsEditor::AddMachine));
                    },
                )),
        );

        card
    }))
}

fn machine_prefs_list_row(
    machine: &MachineRecord,
    selected: bool,
    active_editor: Signal<Option<MachinePrefsEditor>>,
) -> impl IntoElement {
    let id = machine.id;
    let slug = slugify(&machine.name);
    let test_id = format!("prefs-machine-item-{slug}");

    let row_bg = if selected {
        palette::nav_active_bg()
    } else {
        AdaptiveColor::TRANSPARENT
    };
    let title_color = if selected {
        palette::nav_active_fg()
    } else {
        palette::text_primary()
    };
    let subtitle_color = if selected {
        AdaptiveColor::new(rgba(0xFFFFFFD9), rgba(0xFFFFFFD9))
    } else {
        palette::text_muted()
    };

    button()
        .test_id(&test_id)
        .accessibility_label(machine.name.clone())
        .on_press(move || {
            active_editor.set(None);
            store::select_prefs_machine(id);
        })
        .w_full()
        .rounded(px(8.0))
        .px(px(10.0))
        .py(px(7.5))
        .items_start()
        .gap(px(1.5))
        .bg(row_bg)
        .hover(move |s| {
            if selected {
                s
            } else {
                s.bg(palette::sidebar_hover_bg())
            }
        })
        .active(|s| s.opacity(0.85))
        .child(
            text(machine.name.clone())
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(title_color),
        )
        .child(
            text(machine.prefs_os_short.clone())
                .text_size(px(11.5))
                .text_color(subtitle_color),
        )
}

#[allow(clippy::too_many_arguments)]
fn machines_detail_column(
    active_editor: Signal<Option<MachinePrefsEditor>>,
    draft_text: Signal<String>,
    draft_add_name: Signal<String>,
    draft_add_ipv4: Signal<String>,
    draft_add_port: Signal<String>,
    draft_add_user: Signal<String>,
    draft_add_platform: Signal<MachinePlatform>,
) -> impl IntoElement {
    view()
        .test_id("prefs-machine-detail")
        .flex_1()
        .min_w(px(0.0))
        .gap(px(14.0))
        .child(dynamic(move || {
            let editor = active_editor.get();
            if editor == Some(MachinePrefsEditor::AddMachine) {
                return add_machine_prefs_card(
                    active_editor,
                    draft_add_name,
                    draft_add_ipv4,
                    draft_add_port,
                    draft_add_user,
                    draft_add_platform,
                )
                .into_element();
            }

            let fleet = store::machines_fleet();
            if let Some(machine) = store::selected_prefs_machine() {
                machine_prefs_detail_pane(machine, fleet.bruk_schema, active_editor, draft_text)
                    .into_element()
            } else {
                grouped_card("Machines")
                    .child(card_divider())
                    .child(
                        view().p(px(16.0)).child(
                            text(
                                "No machines configured yet. Add a remote SSH host to get started.",
                            )
                            .text_size(px(12.5))
                            .text_color(palette::text_muted()),
                        ),
                    )
                    .into_element()
            }
        }))
}

fn add_machine_prefs_card(
    active_editor: Signal<Option<MachinePrefsEditor>>,
    draft_name: Signal<String>,
    draft_ipv4: Signal<String>,
    draft_port: Signal<String>,
    draft_user: Signal<String>,
    draft_platform: Signal<MachinePlatform>,
) -> impl IntoElement {
    let platform = draft_platform.get();
    let submit = move || {
        let name = draft_name.get_untracked();
        let ipv4 = draft_ipv4.get_untracked();
        let port = draft_port.get_untracked();
        let user = draft_user.get_untracked();
        let selected_platform = draft_platform.get_untracked();
        if store::add_prefs_machine(&name, &ipv4, &port, &user, selected_platform) {
            active_editor.set(None);
        }
    };

    view()
        .gap(px(12.0))
        .child(
            view().gap(px(1.5)).child(
                text("Add machine")
                    .text_size(px(16.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(palette::text_primary()),
            ),
        )
        .child(
            grouped_card("SSH connection").child(card_divider()).child(
                view()
                    .p(px(16.0))
                    .gap(px(12.0))
                    .child(form_field(
                        "Machine name",
                        input()
                            .test_id("prefs-new-machine-name")
                            .value(move || draft_name.get())
                            .on_change(move |v: &str| draft_name.set(v.to_owned()))
                            .placeholder("e.g. build-box-02")
                            .app_class("font-mono")
                            .px(px(10.0))
                            .py(px(7.0))
                            .border_1()
                            .border_color(palette::border_color())
                            .bg(palette::card_inset_bg())
                            .rounded(px(7.0))
                            .text_color(palette::text_primary()),
                    ))
                    .child(
                        view()
                            .flex_row()
                            .gap(px(12.0))
                            .child(
                                view().flex_1().child(form_field(
                                    "IPv4 or hostname",
                                    input()
                                        .test_id("prefs-new-machine-ipv4")
                                        .value(move || draft_ipv4.get())
                                        .on_change(move |v: &str| draft_ipv4.set(v.to_owned()))
                                        .placeholder("10.0.4.55")
                                        .app_class("font-mono")
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .border_1()
                                        .border_color(palette::border_color())
                                        .bg(palette::card_inset_bg())
                                        .rounded(px(7.0))
                                        .text_color(palette::text_primary()),
                                )),
                            )
                            .child(
                                view().w(px(96.0)).child(form_field(
                                    "Port",
                                    input()
                                        .test_id("prefs-new-machine-port")
                                        .value(move || draft_port.get())
                                        .on_change(move |v: &str| draft_port.set(v.to_owned()))
                                        .placeholder("22")
                                        .app_class("font-mono")
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .border_1()
                                        .border_color(palette::border_color())
                                        .bg(palette::card_inset_bg())
                                        .rounded(px(7.0))
                                        .text_color(palette::text_primary()),
                                )),
                            )
                            .child(
                                view().flex_1().child(form_field(
                                    "SSH user",
                                    input()
                                        .test_id("prefs-new-machine-user")
                                        .value(move || draft_user.get())
                                        .on_change(move |v: &str| draft_user.set(v.to_owned()))
                                        .placeholder("bruk")
                                        .app_class("font-mono")
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .border_1()
                                        .border_color(palette::border_color())
                                        .bg(palette::card_inset_bg())
                                        .rounded(px(7.0))
                                        .text_color(palette::text_primary()),
                                )),
                            ),
                    )
                    .child(form_field(
                        "Platform",
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(machine_platform_option(
                                MachinePlatform::Linux,
                                platform,
                                draft_platform,
                            ))
                            .child(machine_platform_option(
                                MachinePlatform::Mac,
                                platform,
                                draft_platform,
                            ))
                            .child(machine_platform_option(
                                MachinePlatform::Windows,
                                platform,
                                draft_platform,
                            )),
                    ))
                    .child(
                        text(
                            "Bruk only connects with SSH keys from the macOS Keychain SSH agent. Password sign-in is not supported.",
                        )
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                    )
                    .child(preferences_error_banner())
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap(px(8.0))
                            .child(secondary_button("Cancel", move || {
                                store::clear_preferences_messages();
                                active_editor.set(None);
                            }))
                            .child(
                                button()
                                    .test_id("prefs-new-machine-submit")
                                    .on_press(submit)
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(7.0))
                                    .bg(palette::nav_active_bg())
                                    .active(|s| s.opacity(0.8))
                                    .child(
                                        text("Add Machine")
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette::nav_active_fg()),
                                    ),
                            ),
                    ),
            ),
        )
}

fn machine_platform_option(
    platform: MachinePlatform,
    active: MachinePlatform,
    draft_platform: Signal<MachinePlatform>,
) -> impl IntoElement {
    let selected = platform == active;
    button()
        .test_id(&format!(
            "prefs-new-machine-platform-{}",
            platform.short_badge()
        ))
        .on_press(move || draft_platform.set(platform))
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(6.5))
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
            text(platform.display_name())
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if selected {
                    palette::link_blue()
                } else {
                    palette::text_secondary()
                }),
        )
}

fn machine_prefs_detail_pane(
    machine: MachineRecord,
    bruk_schema: u32,
    active_editor: Signal<Option<MachinePrefsEditor>>,
    draft_text: Signal<String>,
) -> impl IntoElement {
    let id = machine.id;
    let is_local = machine.is_local;
    let editor = active_editor.get();

    let is_changing_user = editor == Some(MachinePrefsEditor::ChangeUser(id));
    let is_editing_jump_host = editor == Some(MachinePrefsEditor::EditJumpHost(id));
    let is_showing_host_key = editor == Some(MachinePrefsEditor::ShowHostKey(id));
    let is_changing_ssh_key = editor == Some(MachinePrefsEditor::ChangeSshKey(id));
    let is_changing_core_updates = editor == Some(MachinePrefsEditor::ChangeCoreUpdates(id));
    let is_confirming_claude_signout = editor
        == Some(MachinePrefsEditor::ConfirmAgentSignOut(
            id,
            MachineAgentKind::ClaudeCode,
        ));
    let is_confirming_codex_signout = editor
        == Some(MachinePrefsEditor::ConfirmAgentSignOut(
            id,
            MachineAgentKind::Codex,
        ));
    let is_changing_sessions = editor == Some(MachinePrefsEditor::ChangeSessionsAtOnce(id));
    let is_editing_projects = editor == Some(MachinePrefsEditor::EditProjects(id));
    let is_confirming_remove = editor == Some(MachinePrefsEditor::ConfirmRemove(id));

    let status_color = match machine.status {
        MachineConnectionStatus::Connected => palette::success_text(),
        MachineConnectionStatus::Disconnected => palette::workflow_now_amber(),
        MachineConnectionStatus::NotSyncing | MachineConnectionStatus::Unreachable => {
            palette::destructive_text()
        }
    };

    let schema_color = match machine.compatibility(bruk_schema) {
        SchemaCompatibility::InSync => {
            if machine.status.is_offline() {
                palette::text_muted()
            } else {
                palette::success_text()
            }
        }
        SchemaCompatibility::CoreUpdateSuggested => palette::pill_warning_text(),
        SchemaCompatibility::NeedsNewerBruk => palette::destructive_text(),
    };

    let current_user = machine.ssh_user.clone();
    let current_jump = machine.jump_host.clone().unwrap_or_default();
    let has_jump = machine.jump_host.is_some();
    let current_ssh_key = machine.ssh_key_name.clone();
    let current_sessions = machine.max_sessions_at_once.to_string();
    let machine_name_for_claude = machine.name.clone();
    let machine_name_for_codex = machine.name.clone();
    let machine_name_for_remove = machine.name.clone();
    let host_key_full = machine.host_key_full.clone();
    let host_key_type = machine.host_key_type.clone();
    let host_key_fp = machine.host_key_fingerprint.clone();
    let host_key_trusted = machine.host_key_trusted_on.clone();
    let current_policy = machine.core_update_policy;
    let allowed_projects = machine.allowed_projects.clone();
    let claude_signed_in = machine.claude_signed_in;
    let codex_signed_in = machine.codex_signed_in;

    // --- System card ---
    let system_card = grouped_card("System")
        .child(card_divider())
        .child(static_row(
            "Operating system",
            machine.os_detail.clone(),
            false,
        ))
        .child(card_divider())
        .child(static_row("Kernel", machine.kernel.clone(), true))
        .child(card_divider())
        .child(static_row(
            "Architecture",
            machine.architecture.clone(),
            true,
        ))
        .child(card_divider())
        .child(static_row(
            "Hardware",
            machine.hardware_memory.clone(),
            false,
        ))
        .child(card_divider())
        .child(static_row("Hostname", machine.hostname.clone(), true));

    // --- Access card ---
    let port_display = if is_local {
        "Local socket".to_owned()
    } else {
        machine.ssh_port.to_string()
    };

    let user_row = view()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .child(
            view()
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
                        .child(row_label("User"))
                        .child(
                            text(machine.ssh_user.clone())
                                .test_id("prefs-machine-user")
                                .shrink_and_wrap()
                                .app_class("font-mono")
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(when(
                    move || !is_local,
                    move || {
                        let user_val = current_user.clone();
                        secondary_button_id("prefs-machine-change-user", "Change...", move || {
                            store::clear_preferences_messages();
                            draft_text.set(user_val.clone());
                            active_editor.set(Some(MachinePrefsEditor::ChangeUser(id)));
                        })
                    },
                )),
        )
        .child(when(
            move || is_changing_user,
            move || {
                inline_single_field_editor(
                    draft_text,
                    "SSH username",
                    true,
                    "Save User",
                    move || {
                        if store::update_prefs_machine_user(id, &draft_text.get_untracked()) {
                            active_editor.set(None);
                        }
                    },
                    move || {
                        store::clear_preferences_messages();
                        active_editor.set(None);
                    },
                )
            },
        ));

    let jump_value_el = match machine.jump_host.clone() {
        // A host has no place to break and its end matters: it keeps to one line beside its
        // button, cut in its middle.
        Some(host) => text(host)
            .shrink_and_truncate_middle()
            .app_class("font-mono"),
        None => text("None").shrink_and_wrap(),
    }
    .test_id("prefs-machine-jump-host")
    .text_size(px(12.5))
    .text_color(palette::text_primary());

    let jump_row = view()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .child(
            view()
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
                        .child(row_label("Jump host"))
                        .child(jump_value_el),
                )
                .child(when(
                    move || !is_local,
                    move || {
                        let jump_val = current_jump.clone();
                        let btn_label = if has_jump { "Change..." } else { "Add..." };
                        secondary_button_id("prefs-machine-edit-jump-host", btn_label, move || {
                            store::clear_preferences_messages();
                            draft_text.set(jump_val.clone());
                            active_editor.set(Some(MachinePrefsEditor::EditJumpHost(id)));
                        })
                    },
                )),
        )
        .child(when(
            move || is_editing_jump_host,
            move || {
                inline_single_field_editor(
                    draft_text,
                    "bastion.example.com (blank for None)",
                    true,
                    "Save Jump Host",
                    move || {
                        if store::update_prefs_machine_jump_host(id, &draft_text.get_untracked()) {
                            active_editor.set(None);
                        }
                    },
                    move || {
                        store::clear_preferences_messages();
                        active_editor.set(None);
                    },
                )
            },
        ));

    let host_key_row = view()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .child(
            view()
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
                        .child(row_label("Host key"))
                        .child(
                            view().flex_1().min_w(px(0.0)).child(
                                text(machine.host_key_summary())
                                    .app_class("font-mono")
                                    .text_size(px(12.0))
                                    .text_color(palette::text_primary()),
                            ),
                        ),
                )
                .child(when(
                    move || !is_local,
                    move || {
                        let btn_label = if is_showing_host_key { "Hide" } else { "Show" };
                        secondary_button_id("prefs-machine-show-host-key", btn_label, move || {
                            if active_editor.get_untracked()
                                == Some(MachinePrefsEditor::ShowHostKey(id))
                            {
                                active_editor.set(None);
                            } else {
                                active_editor.set(Some(MachinePrefsEditor::ShowHostKey(id)));
                            }
                        })
                    },
                )),
        )
        .child(when(
            move || is_showing_host_key,
            move || {
                view()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::card_inset_bg())
                    .p(px(10.0))
                    .gap(px(4.0))
                    .child(
                        text(format!(
                            "Trusted host key · {} · {} · verified {}",
                            host_key_type, host_key_fp, host_key_trusted
                        ))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                    )
                    .child(
                        text(host_key_full.clone())
                            .app_class("font-mono")
                            .text_size(px(11.0))
                            .text_color(palette::text_muted()),
                    )
            },
        ));

    let access_card = grouped_card("Access")
        .child(card_divider())
        .child(static_row("IPv4", machine.ipv4.clone(), true))
        .child(card_divider())
        .child(static_row("IPv6", machine.ipv6.clone(), true))
        .child(card_divider())
        .child(static_row("Port", port_display, true))
        .child(card_divider())
        .child(user_row)
        .child(card_divider())
        .child(jump_row)
        .child(card_divider())
        .child(host_key_row);

    // --- SSH key card ---
    let ssh_key_row = view()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .child(
            view()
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
                        .child(row_label("Key in use"))
                        .child(
                            text(machine.ssh_key_in_use_label())
                                .test_id("prefs-machine-ssh-key")
                                .shrink_and_wrap()
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(when(
                    move || !is_local,
                    move || {
                        let key_val = current_ssh_key.clone();
                        secondary_button_id(
                            "prefs-machine-change-ssh-key",
                            "Change...",
                            move || {
                                store::clear_preferences_messages();
                                draft_text.set(key_val.clone());
                                active_editor.set(Some(MachinePrefsEditor::ChangeSshKey(id)));
                            },
                        )
                    },
                )),
        )
        .child(when(
            move || is_changing_ssh_key,
            move || ssh_key_picker_editor(id, draft_text, active_editor),
        ));

    let ssh_key_card = grouped_card("SSH key")
        .child(card_divider())
        .child(ssh_key_row)
        .child(card_divider())
        .child(static_row(
            "Fingerprint",
            machine.ssh_key_short_fingerprint.clone(),
            true,
        ))
        .child(card_divider())
        .child(static_row(
            "Provided by",
            machine.ssh_key_provider.clone(),
            false,
        ))
        .child(
            view().px(px(16.0)).pt(px(2.0)).pb(px(12.0)).child(
                text("Bruk only connects with SSH keys. Password sign-in is not supported.")
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            ),
        );

    // --- Bruk core card ---
    let data_schema_row = view()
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
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .child(row_label("Data schema"))
                .child(
                    text(machine.data_schema_detail(bruk_schema))
                        .test_id("prefs-machine-data-schema")
                        .shrink_and_wrap()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(schema_color),
                ),
        )
        .child(secondary_button_id(
            "prefs-machine-check-core",
            "Check Now",
            move || store::check_prefs_machine_core(id),
        ));

    let core_updates_row = view()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .child(
            view()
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
                        .child(row_label("Core updates"))
                        .child(
                            text(machine.core_update_policy.label())
                                .test_id("prefs-machine-core-updates")
                                .shrink_and_wrap()
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(secondary_button_id(
                    "prefs-machine-change-core-updates",
                    "Change...",
                    move || {
                        store::clear_preferences_messages();
                        if active_editor.get_untracked()
                            == Some(MachinePrefsEditor::ChangeCoreUpdates(id))
                        {
                            active_editor.set(None);
                        } else {
                            active_editor.set(Some(MachinePrefsEditor::ChangeCoreUpdates(id)));
                        }
                    },
                )),
        )
        .child(when(
            move || is_changing_core_updates,
            move || core_update_policy_picker(id, current_policy, active_editor),
        ));

    let bruk_core_card = grouped_card("Bruk core")
        .child(card_divider())
        .child(static_row("Installed", machine.core_version.clone(), true))
        .child(card_divider())
        .child(data_schema_row)
        .child(card_divider())
        .child(static_row(
            "Install path",
            machine.core_install_path.clone(),
            true,
        ))
        .child(card_divider())
        .child(core_updates_row)
        .child(
            view().px(px(16.0)).pt(px(2.0)).pb(px(12.0)).child(
                text(
                    "Versions only matter when the data schema differs. Bruk and the core compare schemas on every connection.",
                )
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
            ),
        );

    // --- Agents on this machine card ---
    let claude_row = view()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .child(
            view()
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
                        .child(row_label("Claude Code"))
                        .child(
                            view().flex_1().min_w(px(0.0)).child(
                                text(machine.claude_status_summary())
                                    .text_size(px(12.5))
                                    .text_color(palette::text_primary()),
                            ),
                        ),
                )
                .child(secondary_button_id(
                    "prefs-machine-claude-auth",
                    if claude_signed_in {
                        "Sign Out..."
                    } else {
                        "Sign In..."
                    },
                    move || {
                        store::clear_preferences_messages();
                        if claude_signed_in {
                            active_editor.set(Some(MachinePrefsEditor::ConfirmAgentSignOut(
                                id,
                                MachineAgentKind::ClaudeCode,
                            )));
                        } else {
                            active_editor.set(None);
                            store::set_prefs_machine_agent_signed_in(
                                id,
                                MachineAgentKind::ClaudeCode,
                                true,
                            );
                        }
                    },
                )),
        )
        .child(when(
            move || is_confirming_claude_signout,
            move || {
                agent_signout_confirm_banner(
                    id,
                    MachineAgentKind::ClaudeCode,
                    machine_name_for_claude.clone(),
                    active_editor,
                )
            },
        ));

    let codex_row = view()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .child(
            view()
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
                        .child(row_label("Codex"))
                        .child(
                            view().flex_1().min_w(px(0.0)).child(
                                text(machine.codex_status_summary())
                                    .text_size(px(12.5))
                                    .text_color(palette::text_primary()),
                            ),
                        ),
                )
                .child(secondary_button_id(
                    "prefs-machine-codex-auth",
                    if codex_signed_in {
                        "Sign Out..."
                    } else {
                        "Sign In..."
                    },
                    move || {
                        store::clear_preferences_messages();
                        if codex_signed_in {
                            active_editor.set(Some(MachinePrefsEditor::ConfirmAgentSignOut(
                                id,
                                MachineAgentKind::Codex,
                            )));
                        } else {
                            active_editor.set(None);
                            store::set_prefs_machine_agent_signed_in(
                                id,
                                MachineAgentKind::Codex,
                                true,
                            );
                        }
                    },
                )),
        )
        .child(when(
            move || is_confirming_codex_signout,
            move || {
                agent_signout_confirm_banner(
                    id,
                    MachineAgentKind::Codex,
                    machine_name_for_codex.clone(),
                    active_editor,
                )
            },
        ));

    let agents_card = grouped_card("Agents on this machine")
        .child(card_divider())
        .child(claude_row)
        .child(card_divider())
        .child(codex_row);

    // --- Work card ---
    let sessions_row = view()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .child(
            view()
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
                        .child(row_label("Sessions at once"))
                        .child(
                            text(machine.max_sessions_at_once.to_string())
                                .text_size(px(12.5))
                                .tabular_nums()
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(secondary_button_id(
                    "prefs-machine-change-sessions",
                    "Change...",
                    move || {
                        store::clear_preferences_messages();
                        draft_text.set(current_sessions.clone());
                        active_editor.set(Some(MachinePrefsEditor::ChangeSessionsAtOnce(id)));
                    },
                )),
        )
        .child(when(
            move || is_changing_sessions,
            move || sessions_limit_editor(id, draft_text, active_editor),
        ));

    let projects_row = view()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .child(
            view()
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
                        .child(row_label("Projects"))
                        .child(
                            view().flex_1().min_w(px(0.0)).child(
                                text(machine.allowed_projects_summary())
                                    .text_size(px(12.5))
                                    .text_color(palette::text_primary()),
                            ),
                        ),
                )
                .child(secondary_button_id(
                    "prefs-machine-edit-projects",
                    if is_editing_projects {
                        "Done"
                    } else {
                        "Edit..."
                    },
                    move || {
                        store::clear_preferences_messages();
                        if active_editor.get_untracked()
                            == Some(MachinePrefsEditor::EditProjects(id))
                        {
                            active_editor.set(None);
                        } else {
                            active_editor.set(Some(MachinePrefsEditor::EditProjects(id)));
                        }
                    },
                )),
        )
        .child(when(
            move || is_editing_projects,
            move || machine_projects_editor(id, allowed_projects.clone()),
        ));

    let work_card = grouped_card("Work")
        .child(card_divider())
        .child(static_row(
            "Workspace folder",
            machine.workspace_folder.clone(),
            true,
        ))
        .child(card_divider())
        .child(sessions_row)
        .child(card_divider())
        .child(projects_row);

    // --- Detail Header ---
    // A long name is cut with an ellipsis, so the status and Test Connection stay whole.
    let header_row = view()
        .test_id("prefs-machine-header")
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            text(machine.name.clone())
                .test_id("prefs-machine-name")
                .shrink_and_truncate()
                .text_size(px(16.0))
                .font_weight(FontWeight::BOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            view()
                .test_id("prefs-machine-header-actions")
                .flex_shrink_0()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    text(machine.status.label())
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(status_color),
                )
                .child(secondary_button_id(
                    "prefs-machine-test-connection",
                    "Test Connection",
                    move || store::test_prefs_machine_connection(id),
                )),
        );

    let mut container = view()
        .gap(px(14.0))
        .child(header_row)
        .child(preferences_error_banner())
        .child(preferences_feedback_caption())
        .child(system_card)
        .child(access_card)
        .child(ssh_key_card)
        .child(bruk_core_card)
        .child(agents_card)
        .child(work_card);

    if !is_local {
        container = container
            .child(
                view().items_start().child(
                    button()
                        .test_id("prefs-machine-remove")
                        .accessibility_label("Remove Machine...")
                        .on_press(move || {
                            store::clear_preferences_messages();
                            active_editor.set(Some(MachinePrefsEditor::ConfirmRemove(id)));
                        })
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .active(|s| s.opacity(0.8))
                        .child(
                            text("Remove Machine...")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::destructive_text()),
                        ),
                ),
            )
            // The question wraps beside Cancel and Remove Machine, which stay whole.
            .child(when(
                move || is_confirming_remove,
                move || {
                    view()
                        .test_id("prefs-machine-remove-confirmation")
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .p(px(12.0))
                        .rounded(px(9.0))
                        .border_1()
                        .border_color(palette::destructive_text())
                        .bg(palette::card_bg())
                        .child(
                            text(format!(
                                "Remove '{}' from Bruk? Sessions on the host will keep running.",
                                machine_name_for_remove
                            ))
                            .test_id("prefs-machine-remove-question")
                            .shrink_and_wrap()
                            .text_size(px(12.5))
                            .text_color(palette::text_primary()),
                        )
                        .child(
                            view()
                                .flex_shrink_0()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    secondary_button("Cancel", move || {
                                        active_editor.set(None);
                                    })
                                    .test_id("prefs-machine-remove-cancel"),
                                )
                                .child(
                                    button()
                                        .test_id("prefs-machine-remove-confirm")
                                        .on_press(move || {
                                            if store::remove_prefs_machine(id) {
                                                active_editor.set(None);
                                            }
                                        })
                                        .px(px(12.0))
                                        .py(px(6.0))
                                        .rounded(px(7.0))
                                        .bg(palette::destructive_text())
                                        .active(|s| s.opacity(0.8))
                                        .child(
                                            text("Remove Machine")
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette::nav_active_fg()),
                                        ),
                                ),
                        )
                },
            ));
    } else {
        container = container.child(
            text("This Mac is the local machine and cannot be removed.")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    }

    container
}

fn ssh_key_picker_editor(
    machine_id: u64,
    draft_key: Signal<String>,
    active_editor: Signal<Option<MachinePrefsEditor>>,
) -> impl IntoElement {
    const KEY_PRESETS: &[(&str, &str, &str)] = &[
        ("bruk-build", "ED25519", "SHA256:q3Ff…8kPw"),
        ("bruk-ci", "ED25519", "SHA256:k8Lm…2pRt"),
        ("bruk-deploy", "ED25519", "SHA256:z8Kp…1mQr"),
        ("id_ed25519_work", "ED25519", "SHA256:p4Tn…6wVx"),
    ];

    let mut chips = view().flex_row().flex_wrap().gap(px(6.0));
    for (name, key_type, fp) in KEY_PRESETS {
        let name_str = *name;
        let type_str = *key_type;
        let fp_str = *fp;
        chips = chips.child(
            button()
                .test_id(&format!("prefs-machine-ssh-preset-{name_str}"))
                .on_press(move || {
                    if store::update_prefs_machine_ssh_key(machine_id, name_str, type_str, fp_str) {
                        active_editor.set(None);
                    }
                })
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_inset_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text(format!("{name_str} · {type_str}"))
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .text_color(palette::text_secondary()),
                ),
        );
    }

    view()
        .pt(px(4.0))
        .gap(px(8.0))
        .child(chips)
        .child(inline_single_field_editor(
            draft_key,
            "SSH key label in macOS Keychain",
            true,
            "Save Key",
            move || {
                if store::update_prefs_machine_ssh_key(
                    machine_id,
                    &draft_key.get_untracked(),
                    "ED25519",
                    "SHA256:v7Rm…3kLq",
                ) {
                    active_editor.set(None);
                }
            },
            move || {
                store::clear_preferences_messages();
                active_editor.set(None);
            },
        ))
}

fn core_update_policy_picker(
    machine_id: u64,
    current_policy: CoreUpdatePolicy,
    active_editor: Signal<Option<MachinePrefsEditor>>,
) -> impl IntoElement {
    let mut options = view().pt(px(4.0)).gap(px(6.0));
    for policy in CoreUpdatePolicy::ALL {
        let policy_val = *policy;
        let selected = policy_val == current_policy;
        let test_id = match policy_val {
            CoreUpdatePolicy::SuggestAskFirst => "prefs-machine-core-policy-suggest",
            CoreUpdatePolicy::AutoWhenBehind => "prefs-machine-core-policy-auto",
            CoreUpdatePolicy::ManualOnly => "prefs-machine-core-policy-manual",
        };
        options = options.child(
            button()
                .test_id(test_id)
                .on_press(move || {
                    store::set_prefs_machine_core_update_policy(machine_id, policy_val);
                    active_editor.set(None);
                })
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(7.0))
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
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text(policy_val.label())
                        .text_size(px(12.0))
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if selected {
                            palette::link_blue()
                        } else {
                            palette::text_primary()
                        }),
                )
                .child(when(
                    move || selected,
                    || icons::check(palette::link_blue()),
                )),
        );
    }
    options
}

/// Asks whether to sign the agent out on the machine. The question wraps beside Cancel and Sign
/// Out, which stay whole.
fn agent_signout_confirm_banner(
    machine_id: u64,
    agent: MachineAgentKind,
    machine_name: String,
    active_editor: Signal<Option<MachinePrefsEditor>>,
) -> impl IntoElement {
    let id = match agent {
        MachineAgentKind::ClaudeCode => "prefs-machine-claude-signout",
        MachineAgentKind::Codex => "prefs-machine-codex-signout",
    };
    view()
        .test_id(&format!("{id}-confirmation"))
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .p(px(10.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .child(
            text(format!(
                "Sign out of {} in Bruk's isolated config on {}?",
                agent.label(),
                machine_name
            ))
            .test_id(&format!("{id}-question"))
            .shrink_and_wrap()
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
                    secondary_button("Cancel", move || {
                        active_editor.set(None);
                    })
                    .test_id(&format!("{id}-cancel")),
                )
                .child(
                    button()
                        .test_id(&format!("{id}-confirm"))
                        .on_press(move || {
                            store::set_prefs_machine_agent_signed_in(machine_id, agent, false);
                            active_editor.set(None);
                        })
                        .px(px(11.0))
                        .py(px(5.5))
                        .rounded(px(7.0))
                        .bg(palette::destructive_text())
                        .active(|s| s.opacity(0.8))
                        .child(
                            text("Sign Out")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                ),
        )
}

fn sessions_limit_editor(
    machine_id: u64,
    draft_sessions: Signal<String>,
    active_editor: Signal<Option<MachinePrefsEditor>>,
) -> impl IntoElement {
    let mut chips = view().flex_row().flex_wrap().gap(px(6.0));
    for count in [1u32, 2, 4, 6, 8] {
        let count_str = count.to_string();
        chips = chips.child(
            button()
                .test_id(&format!("prefs-machine-sessions-preset-{count}"))
                .on_press(move || {
                    if store::update_prefs_machine_max_sessions(machine_id, &count_str) {
                        active_editor.set(None);
                    }
                })
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_inset_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text(count.to_string())
                        .text_size(px(12.0))
                        .tabular_nums()
                        .text_color(palette::text_secondary()),
                ),
        );
    }

    view()
        .pt(px(4.0))
        .gap(px(8.0))
        .child(chips)
        .child(inline_single_field_editor(
            draft_sessions,
            "1 to 32",
            true,
            "Save Limit",
            move || {
                if store::update_prefs_machine_max_sessions(
                    machine_id,
                    &draft_sessions.get_untracked(),
                ) {
                    active_editor.set(None);
                }
            },
            move || {
                store::clear_preferences_messages();
                active_editor.set(None);
            },
        ))
}

fn machine_projects_editor(machine_id: u64, allowed_projects: Vec<String>) -> impl IntoElement {
    let available = store::available_machine_project_names();
    let mut chips = view().flex_row().flex_wrap().gap(px(8.0)).pt(px(4.0));
    for project in available {
        let allowed = allowed_projects.iter().any(|p| p == &project);
        let slug = slugify(&project);
        let project_for_click = project.clone();
        chips = chips.child(
            button()
                .test_id(&format!("prefs-machine-project-{slug}"))
                .accessibility_label(format!("Toggle project {project}"))
                .on_press(move || {
                    store::toggle_prefs_machine_project(machine_id, &project_for_click)
                })
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(if allowed {
                    palette::card_selected_border()
                } else {
                    palette::border_color()
                })
                .bg(if allowed {
                    palette::card_selected_bg()
                } else {
                    palette::control_bg()
                })
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(
                    text(if allowed { "✓" } else { "+" })
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if allowed {
                            palette::link_blue()
                        } else {
                            palette::text_muted()
                        }),
                )
                .child(
                    text(project)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if allowed {
                            palette::link_blue()
                        } else {
                            palette::text_secondary()
                        }),
                ),
        );
    }
    chips
}

fn secondary_button_id(
    test_id: &str,
    label: &'static str,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .accessibility_label(label)
        .on_press(on_press)
        .flex_shrink_0()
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

fn slugify(value: &str) -> String {
    value
        .to_ascii_lowercase()
        .replace(|c: char| !c.is_ascii_alphanumeric(), "-")
}

// --- Advanced Tab -----------------------------------------------------------------------

fn advanced_tab() -> impl IntoElement {
    let ssh_sock_draft = signal(store::preferences().advanced.ssh_auth_sock);
    let apply_ssh_sock = move |value: &str| {
        store::set_ssh_auth_sock(value);
        ssh_sock_draft.set(store::preferences().advanced.ssh_auth_sock);
    };

    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .p(px(22.0))
            .gap(px(16.0))
            .child(dynamic(move || {
                let prefs = store::preferences().advanced;
                let unavailable = || "Unavailable".to_owned();
                let (home_root, db_path, projects_dir, runs_dir) = store::home_paths_display()
                    .unwrap_or_else(|| {
                        (unavailable(), store::db_path_display(), unavailable(), unavailable())
                    });

                view()
                    .gap(px(16.0))
                    .child({
                        let mut card = grouped_card("Bruk Folder")
                            .child(card_divider())
                            .child(setting_row(
                                "Location",
                                home_root,
                                button()
                                    .accessibility_label("Show Bruk Folder in Finder")
                                    .on_press(reveal_bruk_folder)
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(7.0))
                                    .border_1()
                                    .border_color(palette::border_color())
                                    .bg(palette::control_bg())
                                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                                    .active(|s| s.opacity(0.8))
                                    .child(
                                        text("Show in Finder")
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette::text_primary()),
                                    ),
                            ));
                        if store::folder_icon_available() {
                            card = card.child(card_divider()).child(folder_icon_row());
                        }
                        card
                            .child(card_divider())
                            .child(static_row("SQLite database", db_path, true))
                            .child(card_divider())
                            .child(static_row("Cloned projects", projects_dir, true))
                            .child(card_divider())
                            .child(static_row("Run workspaces", runs_dir, true))
                    })
                    .child(ssh_agent_card(ssh_sock_draft, apply_ssh_sock))
                    .child({
                        let mut card = grouped_card("Diagnostics & Worktrees");
                        // Saved, but step logs don't change by it yet.
                        if factory_flags::pending_settings() {
                            card = card.child(card_divider()).child(toggle_row(
                                "Verbose step logs",
                                "Capture full tool call payloads and stdout streams for every step.",
                                prefs.verbose_step_logs,
                                store::toggle_verbose_step_logs,
                            ));
                        }
                        card
                            .child(card_divider())
                            .child(toggle_row(
                                "Keep failed git worktrees",
                                "Keep a failed or stopped run's worktree for inspection. When off, it's removed unless it has uncommitted changes.",
                                prefs.keep_worktrees_on_failure,
                                store::toggle_keep_worktrees_on_failure,
                            ))
                            .child(card_divider())
                            .child(setting_row(
                                "Log retention",
                                "Days to keep each run's folder in Run workspaces. Older ones are deleted when Bruk starts, except worktrees with uncommitted changes.",
                                stepper_control(
                                    format!("{} days", prefs.log_retention_days),
                                    "Decrease log retention",
                                    "Increase log retention",
                                    || store::step_log_retention_days(-7),
                                    || store::step_log_retention_days(7),
                                ),
                            ))
                    })
                    // The message, such as what Reset deleted, wraps in the room Reset leaves it,
                    // and Reset stays whole beside it.
                    .child(
                        view()
                            .test_id("prefs-reset-row")
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(16.0))
                            .child(
                                view()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(preferences_feedback_caption()),
                            )
                            .child(
                                button()
                                    .test_id("prefs-reset-defaults")
                                    .flex_shrink_0()
                                    .on_press(store::reset_preferences_to_defaults)
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(7.0))
                                    .border_1()
                                    .border_color(palette::border_color())
                                    .bg(palette::control_bg())
                                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                                    .active(|s| s.opacity(0.8))
                                    .child(
                                        text("Reset Settings to Defaults")
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette::destructive_text()),
                                    ),
                            ),
                    )
            }))
            .child(reset_bruk_card()),
    )
}

/// Resetting all of Bruk, in a card of its own so it isn't taken for Reset Settings to Defaults
/// above it: the button, or once it's pressed, what goes and what stays, and whether to.
fn reset_bruk_card() -> impl IntoElement {
    let confirming = computed(store::reset_confirming);
    grouped_card("Start Over")
        .child(card_divider())
        .child(dynamic(move || {
            if confirming.get() {
                confirm_reset_bruk().into_element()
            } else {
                reset_bruk_row().into_element()
            }
        }))
}

fn reset_bruk_row() -> impl IntoElement {
    view()
        .child(setting_row(
            "Reset Bruk",
            "Deletes everything Bruk keeps: projects, chats, runs, settings, secrets and installed agents. Your repositories and worktrees stay. Bruk asks first.",
            button()
                .test_id("prefs-reset-bruk")
                .flex_shrink_0()
                .disabled(|| store::reset_unavailable().is_some())
                .on_press(store::ask_to_reset)
                .px(px(12.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .disabled_style(|s| s.opacity(0.45))
                .child(
                    text("Reset Bruk…")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::destructive_text()),
                ),
        ))
        .child(when(
            || store::reset_unavailable().is_some(),
            || {
                view().px(px(16.0)).pb(px(12.0)).child(
                    text(|| store::reset_unavailable().unwrap_or_default())
                        .test_id("prefs-reset-bruk-unavailable")
                        .text_size(px(12.0))
                        .text_color(palette::text_secondary()),
                )
            },
        ))
}

/// Asks whether to reset Bruk, saying what goes, what stays and where.
fn confirm_reset_bruk() -> impl IntoElement {
    // The panel opens at the end of the tab, and after a reset that stopped, with Settings itself:
    // scrolled to once it's laid out, and again once it says why, it can't be missed.
    let panel = element_ref();
    let shown_with = signal(None::<Option<store::ResetFailure>>);
    let scroll_to_panel = move |_: &Bounds<Points>| {
        let failure = untracked(store::reset_failure);
        if shown_with.get_untracked().as_ref() != Some(&failure) {
            shown_with.set(Some(failure));
            panel.reveal(RevealOptions::default());
        }
    };
    let places = store::reset_places();
    let (goes, stays) = places.as_ref().map(what_a_reset_does).unwrap_or_default();
    let afterwards = if places.is_some_and(|places| places.reopens) {
        "Runs, chats and agents still going are stopped first. Afterwards Bruk opens the same folder with a new, empty database."
    } else {
        "Runs, chats and agents still going are stopped first. Afterwards Bruk asks where to keep its data, as on a new install."
    };
    view()
        .test_id("prefs-reset-bruk-panel")
        .element_ref(&panel)
        .on_layout(scroll_to_panel)
        .px(px(16.0))
        .py(px(14.0))
        .gap(px(12.0))
        .child(
            view()
                .gap(px(3.0))
                .child(
                    text(format!("Reset {}? This can't be undone.", store::profile_title()))
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(afterwards)
                        .text_size(px(12.0))
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(dynamic(|| store::reset_failure().map(reset_failure_notice)))
        .child(reset_list("Deleted", "prefs-reset-bruk-goes", goes))
        .child(reset_list("Kept", "prefs-reset-bruk-stays", stays))
        .child(
            text("If you add a project again, the worktrees its runs left are cleaned up as usual, after the days set in Log retention.")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
        .child(reset_bruk_buttons())
}

/// What a reset deletes and what it keeps, each with where it is.
fn what_a_reset_does(places: &store::ResetPlaces) -> (Vec<String>, Vec<String>) {
    let store::ResetPlaces {
        root,
        database,
        modules,
        projects,
        runs,
        chats,
        reopens,
    } = places;
    let profile = store::active_profile();
    let mut goes = vec![
        format!("Bruk's database, with your projects, chats, runs and settings: {database}"),
        if profile.as_ref().is_some_and(|profile| profile.is_fresh()) {
            "Secrets Bruk and its modules keep in memory for this session".to_owned()
        } else {
            "The secrets Bruk and its modules keep in the Keychain for this database".to_owned()
        },
        format!("Installed agents, and their logins that only Bruk has: {modules}"),
        format!(
            "Files of runs and chats that aren't worktrees, such as attachments: {runs} and {chats}"
        ),
    ];
    if profile.as_ref().is_none_or(|p| p.name().is_none()) {
        goes.push(if *reopens {
            "Downloaded updates".to_owned()
        } else {
            "Downloaded updates, and which folder Bruk keeps its data in".to_owned()
        });
    }
    let stays = vec![
        format!(
            "Your repositories, where they are: linked ones, and those Bruk cloned, in {projects} or the folder you chose"
        ),
        format!(
            "Worktrees of runs and chats, with their branches and uncommitted changes: {runs} and {chats}"
        ),
        format!("What repositories hold, .agents/bruk/ included, and any other files in {root}"),
        "Values in your secret managers".to_owned(),
        "Logins other apps use too: Antigravity, Claude Code, your own Codex login, gh, AWS, Google Cloud and SSH".to_owned(),
    ];
    (goes, stays)
}

fn reset_list(title: &'static str, test_id: &str, items: Vec<String>) -> impl IntoElement {
    let mut list = view().test_id(test_id).gap(px(4.0)).child(
        text(title)
            .text_size(px(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_secondary()),
    );
    for item in items {
        list = list.child(reset_list_item(item));
    }
    list
}

fn reset_list_item(item: String) -> impl IntoElement {
    view()
        .flex_row()
        .gap(px(7.0))
        .child(
            text("•")
                .flex_shrink_0()
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
        .child(
            view().flex_1().min_w(px(0.0)).child(
                text(item)
                    .text_size(px(12.0))
                    .text_color(palette::text_primary()),
            ),
        )
}

/// Why the reset stopped, and what is left.
fn reset_failure_notice(failure: store::ResetFailure) -> impl IntoElement {
    let mut notice = view()
        .p(px(12.0))
        .gap(px(6.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::destructive_text())
        .child(
            text(failure.message)
                .test_id("prefs-reset-bruk-failure")
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::destructive_text()),
        );
    for left in failure.left {
        notice = notice.child(reset_list_item(left));
    }
    notice
}

fn reset_bruk_buttons() -> impl IntoElement {
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(
            secondary_button("Cancel", store::cancel_reset)
                .test_id("prefs-reset-bruk-cancel")
                .disabled(store::reset_checking)
                .disabled_style(|s| s.opacity(0.45)),
        )
        .child(when(
            || store::reset_failure().is_some_and(|failure| failure.can_skip_sign_out),
            || {
                secondary_button(
                    "Reset Without Signing Out",
                    store::reset_bruk_without_signing_out,
                )
                .test_id("prefs-reset-bruk-skip-sign-out")
            },
        ))
        .child(
            button()
                .test_id("prefs-reset-bruk-confirm")
                .disabled(store::reset_checking)
                .on_press(store::reset_bruk)
                .px(px(12.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .bg(palette::destructive_text())
                .active(|s| s.opacity(0.8))
                .disabled_style(|s| s.opacity(0.45))
                .child(
                    text(|| {
                        if store::reset_checking() {
                            "Checking the Keychain…"
                        } else {
                            "Reset Bruk"
                        }
                    })
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::nav_active_fg()),
                ),
        )
}

/// Where agents find the SSH agent holding the user's keys (`SSH_AUTH_SOCK`).
fn ssh_agent_card(draft: Signal<String>, apply: impl Fn(&str) + Copy + 'static) -> View {
    let detected = store::detected_ssh_auth_sock();
    let configured = store::preferences().advanced.ssh_auth_sock;
    let description = match (configured.trim().is_empty(), detected.as_deref()) {
        (true, Some(sock)) => format!("Agents use the detected socket: {sock}"),
        (true, None) => {
            "No SSH agent detected. Set a socket so agents can use your SSH keys.".to_owned()
        }
        (false, Some(sock)) => format!("Overrides the detected socket: {sock}"),
        (false, None) => "Agents use this socket. No SSH agent was detected.".to_owned(),
    };
    let missing =
        !configured.trim().is_empty() && !factory_types::expand_tilde(configured.trim()).exists();

    let mut card = grouped_card("SSH Agent")
        .child(card_divider())
        .child(setting_row(
            "SSH_AUTH_SOCK",
            description,
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    input()
                        .test_id("prefs-ssh-auth-sock")
                        .value(move || draft.get())
                        .on_change(move |v: &str| draft.set(v.to_owned()))
                        .on_submit(move |v: &str| apply(v))
                        .placeholder(detected.unwrap_or_else(|| "/path/to/agent.sock".to_owned()))
                        .w(px(240.0))
                        .app_class("font-mono")
                        .px(px(9.0))
                        .py(px(6.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::card_inset_bg())
                        .rounded(px(7.0))
                        .text_color(palette::text_primary()),
                )
                .child(secondary_button("Apply", move || {
                    apply(&draft.get_untracked());
                })),
        ));

    // Quick picks fill in the field; Apply still saves, so the path can be checked first.
    let mut presets = view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(16.0))
        .pb(px(10.0))
        .child(
            text("Fill in:")
                .text_size(px(11.5))
                .text_color(palette::text_secondary()),
        );
    for preset in factory_config::SSH_AGENT_PRESETS {
        let label = if preset.is_installed() {
            format!("{} ✓", preset.label)
        } else {
            preset.label.to_owned()
        };
        let path = preset.socket_path;
        presets = presets.child(
            button()
                .test_id(&format!("prefs-ssh-preset-{}", preset.id))
                .accessibility_label(format!("Fill in the {} SSH agent socket", preset.label))
                .on_press(move || draft.set(path.to_owned()))
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(4.0))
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
                ),
        );
    }
    card = card.child(presets);

    if missing {
        card = card.child(
            view().px(px(16.0)).pb(px(10.0)).child(
                text("Nothing exists at this path yet. Agents will still be given it.")
                    .text_size(px(11.5))
                    .text_color(palette::text_secondary()),
            ),
        );
    }
    card
}

/// Turning Bruk's icon on the Bruk folder on and off, and why that failed.
fn folder_icon_row() -> impl IntoElement {
    view()
        .child(dynamic(|| {
            toggle_row(
                "Bruk icon in Finder",
                "Show Bruk's tree on this folder, in place of any icon you gave it. A new ~/Bruk starts with it; a folder anywhere else doesn't.",
                store::folder_icon_on(),
                store::toggle_folder_icon,
            )
            .into_element()
        }))
        .child(when(
            || store::folder_icon_error().is_some(),
            || {
                view().px(px(16.0)).pb(px(12.0)).child(
                    text(|| store::folder_icon_error().unwrap_or_default())
                        .test_id("prefs-folder-icon-error")
                        .text_size(px(12.0))
                        .text_color(palette::destructive_text()),
                )
            },
        ))
}

fn reveal_bruk_folder() {
    let Some(root) = store::home_root() else {
        return;
    };
    let answer = nsh_core::element::reveal_path(root.clone());
    spawn(async move {
        if let Err(err) = answer.await {
            store::set_status_message(format!(
                "Could not show '{}' in Finder: {err}",
                root.display()
            ));
        }
    });
}

// --- Shared macOS Settings Primitives ---------------------------------------------------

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

fn row_label(label: &str) -> impl IntoElement {
    view().w(px(148.0)).flex_shrink_0().child(
        text(label.to_owned())
            .text_size(px(13.0))
            .text_color(palette::text_muted()),
    )
}

fn static_row(label: &str, value: String, monospace: bool) -> impl IntoElement {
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
        .child(row_label(label))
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
    let label = title.into();
    let a11y_label = label.clone();
    setting_row(
        label,
        subtitle,
        macos_switch(a11y_label, checked, on_toggle),
    )
}

fn macos_switch(label: String, checked: bool, on_toggle: impl Fn() + 'static) -> impl IntoElement {
    button()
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

fn segment_button(
    label: impl Into<String>,
    active: bool,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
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
                .min_w(px(58.0))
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

fn form_field(label: &'static str, control: impl IntoElement) -> impl IntoElement {
    view()
        .gap(px(5.0))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
        .child(control)
}

fn secondary_button(
    label: impl IntoReactive<SharedString>,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button()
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

fn primary_button(label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
    button()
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

fn preferences_error_banner() -> impl IntoElement {
    when(
        || store::preferences_error().is_some(),
        || {
            text(move || store::preferences_error().unwrap_or_default())
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::destructive_text())
        },
    )
}

fn preferences_feedback_caption() -> impl IntoElement {
    when(
        || store::preferences_feedback().is_some(),
        || {
            text(move || store::preferences_feedback().unwrap_or_default())
                .test_id("prefs-feedback")
                .text_size(px(12.0))
                .text_color(palette::text_muted())
        },
    )
}
