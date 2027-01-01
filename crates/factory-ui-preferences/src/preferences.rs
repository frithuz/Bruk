//! Native macOS Preferences window (`⌘,`) with a settings sidebar and provider account management.

use factory_config::{AgentAccount, AppPreferences, DefaultLandingView, PreferencesTab};
use factory_machines::{
    CoreUpdatePolicy, MachineAgentKind, MachineConnectionStatus, MachinePlatform, MachineRecord,
    SchemaCompatibility,
};
use factory_module_api::agent::AccountRef;
use factory_types::{
    AgentProviderId, AppearanceMode, DEFAULT_MONO_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY,
    FontPreference,
};
use factory_ui_common::confirmation::confirm_destructive;
use factory_ui_common::controls::{
    button, detail_tab, detail_tabs, focus_ring, input, integer_setting, number_input,
    radio_option, radio_row,
};
use nsh_core::{
    desktop::{TitleBarOptions, TitleBarStyle, WindowAttributes, WindowKind, WindowPosition},
    element::desktop::{current_window, window},
    prelude::*,
};

use factory_store::{self as store, GeneralFlag};
use factory_ui_kit::{icons, long_text::TextInRow, palette, sidebar};

use crate::agent_module_page::{AgentModulePageUi, agent_module_page, readiness};
use crate::modules_tab::{self, SettingsEntry};

mod telemetry;

const SIDEBAR_WIDTH: f32 = 180.0;
const DEFAULT_WIDTH: f32 = 860.0 + SIDEBAR_WIDTH;

/// Active inline editor or disclosure panel inside the Machines detail pane.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MachinePrefsEditor {
    AddMachine,
    ChangeUser(u64),
    EditJumpHost(u64),
    ShowHostKey(u64),
    ChangeSshKey(u64),
    ChangeCoreUpdates(u64),
    ChangeSessionsAtOnce(u64),
    EditProjects(u64),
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
    attrs.minimizable = Some(false);
    attrs.maximizable = Some(false);
    attrs.taskbar = Some(false);

    let nav = Navigation::new();
    window()
        .id("preferences")
        .kind(WindowKind::Normal)
        .parent(store::MAIN_WINDOW_ID)
        .default_size(Size::new(px(DEFAULT_WIDTH), px(740.0)))
        .default_position(WindowPosition::ParentCenter)
        .title(move || store::window_title(&nav.title()))
        .attributes(move || {
            // Escape belongs to the reset dialog while it is open.
            let mut attrs = attrs.clone();
            attrs.close_on_escape = Some(!store::reset_confirming());
            attrs
        })
        .open(store::preferences_open)
        .on_open_change(|change| {
            if !change.open {
                store::close_font_picker();
                store::close_preferences();
            }
        })
        .content(move || preferences_surface(nav))
}

#[derive(Clone, Copy)]
struct Navigation {
    entries: Memo<Vec<SettingsEntry>>,
    active: Memo<Option<SettingsEntry>>,
}

impl Navigation {
    fn new() -> Self {
        let entries = computed(modules_tab::settings_entries);
        // If a package disappears or needs a fresh review, show its parent section.
        let active = computed(move || {
            let id = store::preferences_module()?;
            let section = store::preferences_tab();
            entries.with(|entries| {
                entries
                    .iter()
                    .find(|e| e.section == section && e.id == id)
                    .cloned()
            })
        });
        Self { entries, active }
    }

    fn title(self) -> String {
        let section = store::preferences_tab().label();
        match self.active.get() {
            Some(entry) => format!("{section} › {}", entry.name),
            None => section.to_owned(),
        }
    }

    fn selected(self, tab: PreferencesTab) -> bool {
        store::preferences_tab() == tab && self.active.with(Option::is_none)
    }
}

fn preferences_surface(nav: Navigation) -> impl IntoElement {
    store::set_preferences_focused(true);
    current_window().on_focus_change(store::set_preferences_focused);

    let surface = signal(Size::new(px(DEFAULT_WIDTH), px(740.0)));
    view()
        .test_id("prefs-surface")
        .on_layout(move |bounds: &Bounds<Points>| surface.set(bounds.size))
        .flex_1()
        .min_h(px(0.0))
        .bg(palette::canvas_bg())
        .text_color(palette::text_primary())
        .child(
            nsh_base::title_bar()
                .test_id("preferences-title-bar")
                .h(px(38.0))
                .flex_shrink_0()
                .justify_center()
                .bg(palette::header_bg())
                .border_b_1()
                .border_color(palette::border_color())
                .child(
                    text(move || nav.title())
                        .shrink_and_truncate()
                        .max_w(relative(0.7))
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .flex_row()
                .child(preferences_sidebar(nav))
                .child(
                    view()
                        .test_id("prefs-content")
                        .role(AccessibilityRole::TabPanel)
                        .label(move || nav.title())
                        .flex_1()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .child(when(
                            move || nav.selected(PreferencesTab::General),
                            general_tab,
                        ))
                        .child(when(
                            move || nav.selected(PreferencesTab::Appearance),
                            appearance_tab,
                        ))
                        .child(when(
                            move || nav.selected(PreferencesTab::Providers),
                            providers_tab,
                        ))
                        .child(when(
                            move || nav.selected(PreferencesTab::Machines),
                            machines_tab,
                        ))
                        .child(when(
                            move || nav.selected(PreferencesTab::Modules),
                            modules_tab::modules_tab,
                        ))
                        .child(when(
                            move || nav.selected(PreferencesTab::Secrets),
                            factory_ui_common::secrets::preferences_secrets_tab,
                        ))
                        .child(when(
                            move || nav.selected(PreferencesTab::Telemetry),
                            telemetry::page,
                        ))
                        .child(when(
                            move || nav.selected(PreferencesTab::Advanced),
                            move || advanced_tab(surface),
                        ))
                        .child(dynamic(move || {
                            nav.active.get().map(modules_tab::settings_page)
                        })),
                ),
        )
}

// --- Preferences sidebar ----------------------------------------------------------------

fn preferences_sidebar(nav: Navigation) -> impl IntoElement {
    let mut tabs = detail_tabs("Preferences")
        .px(px(10.0))
        .py(px(12.0))
        .gap(px(2.0));

    for tab in PreferencesTab::available() {
        tabs = tabs.child(section_button(nav, tab));
        if matches!(tab, PreferencesTab::Modules | PreferencesTab::Telemetry) {
            tabs = tabs.child(each(
                move || {
                    nav.entries.with(|entries| {
                        entries
                            .iter()
                            .filter(|e| e.section == tab)
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                },
                |entry: &SettingsEntry| entry.id.clone(),
                move |entry, _| module_button(nav, entry),
            ));
        }
    }

    scroll()
        .test_id("prefs-sidebar")
        .w(px(SIDEBAR_WIDTH))
        .flex_shrink_0()
        .bg(palette::sidebar_bg())
        .border_r_1()
        .border_color(palette::border_color())
        .child(tabs)
}

fn section_button(nav: Navigation, tab: PreferencesTab) -> impl IntoElement {
    let selected = move || nav.selected(tab);
    let tint = move || {
        if selected() {
            palette::nav_active_fg()
        } else {
            palette::accent_text()
        }
    };
    let test_id = match tab {
        PreferencesTab::General => "prefs-tab-general",
        PreferencesTab::Appearance => "prefs-tab-appearance",
        PreferencesTab::Providers => "prefs-tab-providers",
        PreferencesTab::Machines => "prefs-tab-machines",
        PreferencesTab::Modules => "prefs-tab-modules",
        PreferencesTab::Secrets => "prefs-tab-secrets",
        PreferencesTab::Telemetry => "prefs-tab-telemetry",
        PreferencesTab::Advanced => "prefs-tab-advanced",
    };

    rail_tab(move || tab.label().to_owned(), selected)
        .py(sidebar::metric(7.0, 1.0))
        .test_id(test_id)
        .on_press(move || store::set_preferences_tab(tab))
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(tab_icon(tab, tint).in_sidebar())
        .child(
            text(tab.label())
                .shrink_and_truncate()
                .text_size(sidebar::label(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected() {
                        palette::nav_active_fg()
                    } else {
                        palette::text_primary()
                    }
                }),
        )
}

fn module_button(nav: Navigation, entry: ReadSignal<SettingsEntry>) -> impl IntoElement {
    let selected = move || {
        nav.active.with(|active| {
            active
                .as_ref()
                .is_some_and(|a| entry.with(|e| e.id == a.id))
        })
    };
    let name = move || entry.with(|e| e.name.clone());
    let id = entry.get_untracked().id.replace('.', "-");
    rail_tab(name, selected)
        .py(sidebar::row_padding(7.0))
        .test_id(&format!("prefs-tab-module-{id}"))
        .accessibility_description(move || Some(entry.with(|e| e.id.clone()).into()))
        .on_press(move || entry.get_untracked().open())
        .pl(sidebar::metric(36.0, 4.0))
        .flex_row()
        .items_center()
        .child(
            text(name)
                .shrink_and_truncate()
                .text_size(sidebar::label(12.5))
                .text_color(move || {
                    if selected() {
                        palette::nav_active_fg()
                    } else {
                        palette::text_secondary()
                    }
                }),
        )
}

fn tab_icon(tab: PreferencesTab, color: impl IntoReactive<AdaptiveColor> + 'static) -> icons::Icon {
    match tab {
        PreferencesTab::General => icons::settings_gear(20.0, color),
        PreferencesTab::Appearance => icons::appearance(color),
        PreferencesTab::Providers => icons::providers(color),
        PreferencesTab::Machines => icons::machines_toolbar(color),
        PreferencesTab::Modules => icons::modules(color),
        PreferencesTab::Secrets => icons::secrets(color),
        PreferencesTab::Telemetry => icons::telemetry(color),
        PreferencesTab::Advanced => icons::advanced(color),
    }
}

// --- Providers Tab (matching 17 Preferences.png) ----------------------------------------

fn providers_tab() -> impl IntoElement {
    let add_account = element_ref();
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
                    .child(providers_left_rail(add_account))
                    .child(providers_detail_column(add_account, module_ui)),
            )
            .child(
                text(|| agents_footer(&store::offered_agents()))
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
            ),
    )
}

fn providers_left_rail(add_account: ElementRef) -> impl IntoElement {
    let rows = computed(agent_rows);
    let listed = computed(move || rows.with(|rows| !rows.is_empty()));
    view()
        .test_id("prefs-providers-rail")
        .w(px(236.0))
        .max_w(relative(0.30))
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
            card.child(detail_tabs("Agent accounts").gap(px(10.0)).child(each(
                move || rows.get(),
                |row: &AgentRow| row.id.clone(),
                move |row, _| {
                    [
                        when(
                            move || row.with(|r| r.group_size != 0),
                            move || provider_group_header(&row.get_untracked().provider, row),
                        )
                        .into_element(),
                        provider_list_row(row).into_element(),
                    ]
                },
            )))
        }))
        .child(view().items_start().child(add_account_menu(add_account)))
}

fn add_account_menu(add_account: ElementRef) -> impl IntoElement {
    let trigger = view()
        .element_ref(&add_account)
        .accessible(true)
        .role(AccessibilityRole::Button)
        .label("Add Account")
        .focus_visible(focus_ring)
        .px(px(11.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .child(
            text("Add Account")
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
        .child(icons::caret_down(palette::text_secondary()));

    nsh_base::menu()
        .trigger(trigger)
        .offset(px(6.0))
        .popup_style(|s| {
            s.rounded(px(9.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_bg())
                .p(px(4.0))
        })
        .child(dynamic(move || {
            let offered = store::offered_agents();
            if offered.is_empty() {
                return text(NO_AGENT_MODULE_ON)
                    .w(px(220.0))
                    .px(px(9.0))
                    .py(px(6.0))
                    .text_size(px(12.0))
                    .text_color(palette::text_muted())
                    .into_element();
            }
            nsh_base::menu_list()
                .w(px(226.0))
                .h(px(30.0 * offered.len().min(8) as f32))
                .count(offered.len() as u32)
                .render_item(move |entry: &nsh_base::MenuListEntry| {
                    let provider = offered[entry.index as usize].clone();
                    let added = store::preferences()
                        .agent_accounts()
                        .into_iter()
                        .find(|a| a.provider == provider)
                        .map(|a| a.id.clone());
                    let action = if added.is_some() { "Show" } else { "Add" };
                    let label = format!("{action} {}", store::agent_label(&provider));
                    nsh_base::menu_item()
                        .accessibility_label(label.clone())
                        .on_select(move || {
                            if let Some(id) = &added {
                                store::select_provider(id.clone());
                            } else {
                                store::add_agent_account(&provider);
                            }
                        })
                        .h(px(30.0))
                        .justify_center()
                        .px(px(9.0))
                        .rounded(px(6.0))
                        .focus(|s| s.bg(palette::sidebar_hover_bg()))
                        .child(
                            text(label)
                                .shrink_and_truncate_middle()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        )
                })
                .into_element()
        }))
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
    group_size: usize,
    selected: bool,
}

fn account_label(account: &AgentAccount) -> String {
    if account.id == account.provider.as_str()
        && account
            .display_name
            .eq_ignore_ascii_case(account.provider.as_str())
    {
        store::agent_label(&account.provider)
    } else {
        account.display_name.clone()
    }
}

/// The rows of Settings › Providers' left rail: the listed agents, the one whose page shows
/// selected.
fn agent_rows() -> Vec<AgentRow> {
    let prefs = store::preferences();
    let accounts = listed_agent_accounts(&prefs);
    let selected = shown_agent_id(&accounts, &store::selected_provider_id());
    let mut rows = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for account in &accounts {
        let provider = &account.provider;
        if !seen.insert(provider) {
            continue;
        }
        let group: Vec<_> = accounts
            .iter()
            .filter(|a| &a.provider == provider)
            .collect();
        for (index, account) in group.iter().enumerate() {
            let mut subtitle = prefs.agent_list_subtitle(account);
            if group.len() > 1
                && prefs.default_agent_account_id(provider) == Some(account.id.as_str())
            {
                subtitle = format!("Default · {subtitle}");
            }
            rows.push(AgentRow {
                id: account.id.clone(),
                provider: provider.clone(),
                title: account_label(account),
                subtitle,
                group_size: if index == 0 { group.len() } else { 0 },
                selected: account.id == selected,
            });
        }
    }
    rows
}

/// The provider of the listed agent whose page shows (see [`shown_agent_id`]), if any.
fn shown_agent() -> Option<AccountRef> {
    let prefs = store::preferences();
    let accounts = listed_agent_accounts(&prefs);
    let shown = shown_agent_id(&accounts, &store::selected_provider_id());
    accounts
        .into_iter()
        .find(|account| account.id == shown)
        .and_then(|account| AccountRef::new(&account.provider, &account.id).ok())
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
fn provider_group_header(
    kind: &AgentProviderId,
    row: ReadSignal<AgentRow>,
) -> impl IntoElement + use<> {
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
            text(move || {
                row.with(|r| match r.group_size {
                    1 => "· one account".to_owned(),
                    n => format!("· {n} accounts"),
                })
            })
            .flex_shrink_0()
            .text_size(px(11.5))
            .text_color(palette::text_muted()),
        )
}

/// Shared appearance for the account, module and machine lists. NSH
/// owns the single Tab stop and activation of the focused row.
pub(super) fn rail_tab(
    label: impl Fn() -> String + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
) -> nsh_base::TabElement {
    detail_tab(move || Some(label().into()))
        .selected(selected)
        .w_full()
        .rounded(px(8.0))
        .px(px(8.0))
        .py(px(7.0))
        .bg(move || {
            if selected() {
                palette::nav_active_bg()
            } else {
                palette::transparent()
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
}

fn provider_list_row(row: ReadSignal<AgentRow>) -> impl IntoElement {
    let AgentRow { id, provider, .. } = row.get_untracked();
    let badge_id = format!("prefs-provider-row-{id}-badge");
    let selected = move || row.with(|row| row.selected);
    let title_color = move || {
        if selected() {
            palette::nav_active_fg()
        } else {
            palette::text_primary()
        }
    };

    rail_tab(move || row.with(|row| row.title.clone()), selected)
        .test_id(&format!("prefs-provider-row-{id}"))
        .accessibility_description(move || Some(row.with(|row| row.subtitle.clone()).into()))
        .on_press(move || store::select_provider(id.clone()))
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
                                palette::nav_active_badge_bg()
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
                                .shrink_and_truncate_middle()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(title_color),
                        )
                        .child(
                            text(move || row.with(|row| row.subtitle.clone()))
                                .shrink_and_truncate_middle()
                                .text_size(px(11.5))
                                .text_color(move || {
                                    if selected() {
                                        palette::nav_active_muted_fg()
                                    } else {
                                        palette::text_muted()
                                    }
                                }),
                        ),
                ),
        )
}

fn providers_detail_column(
    add_account: ElementRef,
    module_ui: AgentModulePageUi,
) -> impl IntoElement {
    // Drawn again only when another agent's page shows: what a check finds or a setting saved
    // changes in Preferences updates the parts of the page that show it.
    let shown = computed(shown_agent);
    view()
        .role(AccessibilityRole::TabPanel)
        .label("Account details")
        .flex_1()
        .min_w(px(0.0))
        .gap(px(14.0))
        .child(dynamic(move || match shown.get() {
            Some(provider) => agent_detail_pane(provider, add_account, module_ui),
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
    provider: AccountRef,
    add_account: ElementRef,
    module_ui: AgentModulePageUi,
) -> AnyElement {
    let used_by = computed({
        let provider = provider.clone();
        move || {
            store::preferences()
                .agent_account(provider.id())
                .map(|account| account.used_by_projects.clone())
                .unwrap_or_default()
        }
    });
    view()
        .gap(px(14.0))
        .child(module_detail_header(&provider))
        .child(account_choices(&provider))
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
        .child(remove_agent_button(&provider, add_account))
        .child(preferences_feedback_caption())
        .into_element()
}

/// The provider owns one installation. The rest of this page is for just the selected account.
fn account_choices(account: &AccountRef) -> impl IntoElement {
    let editor = signal(None::<bool>);
    let draft = signal(String::new());
    let account = account.clone();
    let details = computed({
        let account = account.clone();
        move || {
            let prefs = store::preferences();
            let active = prefs
                .agent_account(account.id())
                .map(account_label)
                .unwrap_or_default();
            let default = prefs.default_agent_account_id(account.provider()) == Some(account.id());
            let multiple = store::agent_module_page(&account)
                .descriptor
                .is_some_and(|d| d.supports_accounts());
            (active, default, multiple)
        }
    });
    dynamic(move || {
        let (name, default, multiple) = details.get();
        if let Some(adding) = editor.get() {
            let account = account.clone();
            return inline_single_field_editor(
                "Account name",
                draft,
                "Personal or Work",
                false,
                if adding { "Add" } else { "Save" },
                move || {
                    let name = draft.get_untracked();
                    let ok = if adding {
                        store::add_named_agent_account(account.provider(), &name)
                    } else {
                        store::rename_agent_account(&account, &name)
                    };
                    // Adding selects the new page and disposes this editor.
                    if ok && !adding {
                        editor.set(None);
                    }
                },
                move || {
                    store::clear_preferences_messages();
                    editor.set(None);
                },
            )
            .into_element();
        }
        let mut row = view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                text(if default {
                    format!("{name} · Default")
                } else {
                    name.clone()
                })
                .flex_1()
                .shrink_and_truncate_middle()
                .text_size(px(13.0))
                .text_color(palette::text_primary()),
            )
            .child(
                secondary_button("Rename", move || {
                    store::clear_preferences_messages();
                    draft.set(name.clone());
                    editor.set(Some(false));
                })
                .test_id("prefs-account-rename"),
            );
        if !default {
            let account = account.clone();
            row = row.child(
                secondary_button("Make Default", move || {
                    store::set_default_agent_account(&account)
                })
                .test_id("prefs-account-default"),
            );
        }
        if multiple {
            row = row.child(
                secondary_button("Add Another Account", move || {
                    store::clear_preferences_messages();
                    draft.set(String::new());
                    editor.set(Some(true));
                })
                .test_id("prefs-account-add"),
            );
        }
        row.into_element()
    })
}

/// Remove..., which asks first.
fn remove_agent_button(provider: &AccountRef, add_account: ElementRef) -> impl IntoElement {
    view().flex_row().items_center().child(
        button()
            .test_id(&format!("prefs-{}-remove", provider.provider().as_str()))
            .on_press({
                let provider = provider.clone();
                move || {
                    store::clear_preferences_messages();
                    let provider = provider.clone();
                    let note = store::agent_module_page(&provider)
                        .descriptor
                        .map(|descriptor| descriptor.removal_note)
                        .filter(|note| !note.trim().is_empty())
                        .unwrap_or_else(|| {
                            "Installed files stay available if you add this agent again.".into()
                        });
                    let usage = store::accounts::account_usage(provider.id());
                    let note = if usage.is_empty() {note} else {
                        format!("{note}\n\nThese references will need attention and cannot switch automatically.\n{}", usage.join("\n"))
                    };
                    let name = store::preferences().agent_account(provider.id()).map(account_label)
                        .unwrap_or_else(|| store::agent_label(provider.provider()));
                    confirm_destructive(
                        format!("Remove {name} from Bruk?"),
                        note,
                        "Remove",
                        move || {
                            store::remove_agent_account(&provider);
                            if store::preferences().agent_account(provider.id()).is_none() {
                                add_account.focus();
                            }
                        },
                    );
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

/// The agent's name and what it is, whether it's ready, and Check Again. Each is drawn again only
/// when it changes, and Check Again stays the same button while it says it's checking, so a check
/// landing doesn't swap it out from under a press.
fn module_detail_header(provider: &AccountRef) -> impl IntoElement {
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
            (page.name(provider.provider()), description)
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
        .child(detail_badge(provider.provider()))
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
                            module_readiness(readiness_provider.provider(), state, ready)
                                .into_element()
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
                            .test_id(&format!(
                                "prefs-{}-module-check",
                                provider.provider().as_str()
                            )),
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
    label: &'static str,
    value: Signal<String>,
    placeholder: &'static str,
    monospace: bool,
    save_label: &'static str,
    on_save: impl Fn() + Clone + 'static,
    on_cancel: impl Fn() + 'static,
) -> impl IntoElement {
    let on_submit = on_save.clone();
    let mut field = input(label)
        .test_id("prefs-inline-input")
        .value(move || value.get())
        .on_change(move |v: &str| value.set(v.to_owned()))
        .on_submit(move |_: &str| on_submit())
        .placeholder(placeholder)
        .flex_1()
        .px(px(10.0))
        .py(px(6.5))
        .border_1()
        .border_color(palette::field_border())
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

    let mut landing_picker = radio_row("Default landing view");
    for option in DefaultLandingView::available() {
        landing_picker = landing_picker.child(radio_option(
            option.label(),
            move || store::preferences().general.default_landing_view == option,
            move || store::set_default_landing_view(option),
        ));
    }

    scroll().flex_1().bg(palette::canvas_bg()).child(
        view()
            .flex_1()
            .p(px(22.0))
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
                                input("Default projects folder")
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
            .child(dynamic(move || {
                let prefs = store::preferences().general;
                view().gap(px(16.0))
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
            }))
            .child(
                grouped_card("Subagents")
                    .child(card_divider())
                    .child(setting_row(
                        "Subagents at once",
                        "How many subagents one agent step or chat reply runs at the same time. More wait their turn. A project or workflow can set its own.",
                        integer_setting(
                            "Subagents at once",
                            || store::preferences().general.max_concurrent_subagents,
                            1..=factory_config::MAX_SUBAGENTS_AT_ONCE,
                            1,
                            store::step_max_concurrent_subagents,
                        ),
                    )),
            )
            .child(
                grouped_card("Workflow runs")
                    .child(card_divider())
                    .child(setting_row(
                        "Steps at once",
                        "How many steps of a run run at the same time in its parallel blocks' lanes. More wait their turn, in the order the workflow lists them; an approval gate waiting for you doesn't count. A project or workflow can set its own.",
                        integer_setting(
                            "Steps at once",
                            || store::preferences().general.max_parallel_steps,
                            1..=factory_config::MAX_PARALLEL_STEPS,
                            1,
                            store::step_max_parallel_steps,
                        ),
                    )),
            )
            .child(dynamic(|| software_updates_card(store::preferences().general.auto_check_updates))),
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

fn theme_picker() -> impl IntoElement {
    dynamic(|| {
        let mut choices = vec![nsh_base::SelectItem::new("macos", "macOS")];
        for entry in store::module_themes() {
            choices.push(nsh_base::SelectItem::new(
                entry.reference,
                format!("{} · {}", entry.theme.title, entry.module_name),
            ));
        }
        factory_ui_common::controls::choice_select(
            "Color theme",
            "macOS (saved theme unavailable)",
            choices,
            || {
                Some(
                    store::appearance_settings()
                        .theme
                        .unwrap_or_else(|| "macos".into())
                        .into(),
                )
            },
        )
        .test_id("prefs-color-theme")
        .max_w(relative(0.52))
        .on_change(|value: &Option<SharedString>| {
            if let Some(id) = value {
                store::set_theme((id.as_str() != "macos").then(|| id.to_string()));
            }
        })
    })
}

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
            .child({
                let mut mode_picker = radio_row("Appearance");
                for mode in AppearanceMode::ALL {
                    let active = move || store::preferences().appearance.mode == *mode;
                    let target = *mode;
                    mode_picker =
                        mode_picker.child(radio_option(mode.label(), active, move || {
                            store::set_appearance_mode(target)
                        }));
                }

                let mut size_picker = radio_row("Log & code font size");
                for pt in [11u8, 12, 13, 14] {
                    let active = move || store::preferences().appearance.monospace_font_size == pt;
                    size_picker =
                        size_picker.child(radio_option(format!("{pt} pt"), active, move || {
                            store::set_monospace_font_size(pt)
                        }));
                }

                let ui_font_picker = font_preference_picker(
                    "UI font",
                    || store::preferences().appearance.ui_font,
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
                    "Code & monospace font",
                    || store::preferences().appearance.mono_font,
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
                typography_card = typography_card.child(when(
                    || matches!(store::preferences().appearance.ui_font, FontPreference::Custom(_)),
                    move || custom_font_row(
                        "prefs-ui-font-input",
                        "prefs-ui-font-apply",
                        "e.g. Inter, Helvetica Neue",
                        false,
                        ui_font_draft,
                        store::set_ui_font,
                    )));
                typography_card = typography_card.child(card_divider()).child(setting_row(
                    "Code & monospace font",
                    format!(
                        "Monospace typeface for code, logs, commands, and keys ({DEFAULT_MONO_FONT_FAMILY})."
                    ),
                    mono_font_picker,
                ));
                typography_card = typography_card.child(when(
                    || matches!(store::preferences().appearance.mono_font, FontPreference::Custom(_)),
                    move || custom_font_row(
                        "prefs-mono-font-input",
                        "prefs-mono-font-apply",
                        "e.g. JetBrains Mono, Menlo",
                        true,
                        mono_font_draft,
                        store::set_mono_font,
                    )));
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
                                "Follow macOS or always use the light or dark palette.",
                                mode_picker,
                            ))
                            .child(card_divider())
                            .child(setting_row(
                                "Color theme",
                                "Use macOS colors and your accent, or choose a theme from an enabled module.",
                                theme_picker(),
                            )),
                    )
                    .child(typography_card)
                    .child(
                        grouped_card("Layout")
                            .child(card_divider())
                            .child(dynamic(|| toggle_row(
                                "Compact navigation sidebar",
                                "Narrow the main sidebar. Icon and text sizes follow macOS Appearance settings.",
                                store::preferences().appearance.compact_sidebar,
                                store::toggle_compact_sidebar,
                            ))),
                    )
            }),
    )
}

fn font_preference_picker(
    label: &'static str,
    current: fn() -> FontPreference,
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
    let is_default = move || matches!(current(), FontPreference::Default);
    let is_system = move || matches!(current(), FontPreference::System);
    let is_custom = move || matches!(current(), FontPreference::Custom(_));

    view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            radio_row(label)
                // The group shares a small wrapper with Choose… inside the setting row.
                .max_w(relative(1.0))
                .child(
                    radio_option("Atkinson", is_default, move || {
                        on_select(FontPreference::Default)
                    })
                    .test_id(default_id),
                )
                .child(
                    radio_option("System", is_system, move || {
                        on_select(FontPreference::System)
                    })
                    .test_id(system_id),
                )
                .child(
                    radio_option("Custom", is_custom, move || {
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
    let mut field = input(if monospace {
        "Custom monospace font"
    } else {
        "Custom UI font"
    })
    .test_id(input_test_id)
    .value(move || draft.get())
    .on_change(move |v: &str| draft.set(v.to_owned()))
    .on_submit(move |v: &str| on_apply(FontPreference::Custom(v.trim().to_owned())))
    .placeholder(placeholder)
    .flex_1()
    .px(px(10.0))
    .py(px(6.0))
    .border_1()
    .border_color(palette::field_border())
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

#[derive(Clone, Copy)]
struct NewMachine {
    trigger: ElementRef,
    name: Signal<String>,
    ipv4: Signal<String>,
    port: Signal<String>,
    user: Signal<String>,
    platform: Signal<MachinePlatform>,
}

fn machines_tab() -> impl IntoElement {
    let active_editor = signal(None);
    let draft_text = signal(String::new());
    let add = NewMachine {
        trigger: element_ref(),
        name: signal(String::new()),
        ipv4: signal(String::new()),
        port: signal("22".to_owned()),
        user: signal("bruk".to_owned()),
        platform: signal(MachinePlatform::Linux),
    };

    scroll().flex_1().bg(palette::canvas_bg()).child(
        view().flex_1().p(px(22.0)).child(
            view()
                .flex_row()
                .items_start()
                .gap(px(18.0))
                .child(machines_left_rail(active_editor, add))
                .child(machines_detail_column(active_editor, draft_text, add)),
        ),
    )
}

fn machines_left_rail(
    active_editor: Signal<Option<MachinePrefsEditor>>,
    add: NewMachine,
) -> impl IntoElement {
    let machines = computed(|| store::machines_fleet().machines);
    let selected = computed(move || {
        if active_editor.get() == Some(MachinePrefsEditor::AddMachine) {
            None
        } else {
            store::selected_prefs_machine_id()
        }
    });
    view()
        .w(px(222.0))
        .max_w(relative(0.30))
        .flex_shrink_0()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .p(px(8.0))
        .gap(px(3.0))
        .child(when(
            move || machines.with(Vec::is_empty),
            || {
                text("No machines configured")
                    .px(px(6.0))
                    .py(px(6.0))
                    .text_size(px(12.0))
                    .text_color(palette::text_muted())
            },
        ))
        .child(when(
            move || machines.with(|rows| !rows.is_empty()),
            move || {
                detail_tabs("Configured machines").gap(px(3.0)).child(each(
                    move || machines.get(),
                    |machine: &MachineRecord| machine.id,
                    move |machine, _| machine_prefs_list_row(machine, selected, active_editor),
                ))
            },
        ))
        .child(
            view()
                .pt(px(8.0))
                .px(px(4.0))
                .pb(px(2.0))
                .items_start()
                .child(
                    secondary_button_id("prefs-machine-add", "Add Machine...", move || {
                        store::clear_preferences_messages();
                        add.name.set(String::new());
                        add.ipv4.set(String::new());
                        add.port.set("22".to_owned());
                        add.user.set("bruk".to_owned());
                        add.platform.set(MachinePlatform::Linux);
                        active_editor.set(Some(MachinePrefsEditor::AddMachine));
                    })
                    .element_ref(&add.trigger),
                ),
        )
}

fn machine_prefs_list_row(
    machine: ReadSignal<MachineRecord>,
    selected_id: Memo<Option<u64>>,
    active_editor: Signal<Option<MachinePrefsEditor>>,
) -> impl IntoElement {
    let initial = machine.get_untracked();
    let id = initial.id;
    let slug = slugify(&initial.name);
    let selected = move || selected_id.get() == Some(id);
    rail_tab(move || machine.with(|m| m.name.clone()), selected)
        .test_id(&format!("prefs-machine-item-{slug}"))
        .accessibility_description(move || Some(machine.with(|m| m.prefs_os_short.clone()).into()))
        .on_press(move || {
            active_editor.set(None);
            store::select_prefs_machine(id);
        })
        .px(px(10.0))
        .py(px(7.5))
        .items_start()
        .gap(px(1.5))
        .child(
            text(move || machine.with(|m| m.name.clone()))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || {
                    if selected() {
                        palette::nav_active_fg()
                    } else {
                        palette::text_primary()
                    }
                }),
        )
        .child(
            text(move || machine.with(|m| m.prefs_os_short.clone()))
                .text_size(px(11.5))
                .text_color(move || {
                    if selected() {
                        palette::nav_active_muted_fg()
                    } else {
                        palette::text_muted()
                    }
                }),
        )
}

fn machines_detail_column(
    active_editor: Signal<Option<MachinePrefsEditor>>,
    draft_text: Signal<String>,
    add: NewMachine,
) -> impl IntoElement {
    let selected_id = computed(store::selected_prefs_machine_id);
    view()
        .test_id("prefs-machine-detail")
        .role(AccessibilityRole::TabPanel)
        .label("Machine settings")
        .flex_1()
        .min_w(px(0.0))
        .gap(px(14.0))
        .child(dynamic(move || {
            let editor = active_editor.get();
            if editor == Some(MachinePrefsEditor::AddMachine) {
                return add_machine_prefs_card(active_editor, add).into_element();
            }

            // The policy and project checkboxes report changes immediately. Keep them mounted while
            // editing, and refresh the rest of the detail on close or selection change.
            let detail = || {
                (
                    store::selected_prefs_machine(),
                    store::machines_fleet().bruk_schema,
                )
            };
            let (machine, schema) = if matches!(
                editor,
                Some(
                    MachinePrefsEditor::ChangeCoreUpdates(_) | MachinePrefsEditor::EditProjects(_)
                )
            ) {
                selected_id.get();
                untracked(detail)
            } else {
                detail()
            };
            if let Some(machine) = machine {
                machine_prefs_detail_pane(machine, schema, active_editor, draft_text, add.trigger)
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
    add: NewMachine,
) -> impl IntoElement {
    let NewMachine {
        trigger,
        name: draft_name,
        ipv4: draft_ipv4,
        port: draft_port,
        user: draft_user,
        platform: draft_platform,
    } = add;
    let submit = move || {
        let name = draft_name.get_untracked();
        let ipv4 = draft_ipv4.get_untracked();
        let port = draft_port.get_untracked();
        let user = draft_user.get_untracked();
        let selected_platform = draft_platform.get_untracked();
        if store::add_prefs_machine(&name, &ipv4, &port, &user, selected_platform) {
            active_editor.set(None);
            trigger.focus();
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
                        input("Machine name")
                            .test_id("prefs-new-machine-name")
                            .value(move || draft_name.get())
                            .on_change(move |v: &str| draft_name.set(v.to_owned()))
                            .placeholder("e.g. build-box-02")
                            .app_class("font-mono")
                            .px(px(10.0))
                            .py(px(7.0))
                            .border_1()
                            .border_color(palette::field_border())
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
                                    input("IPv4 address")
                                        .test_id("prefs-new-machine-ipv4")
                                        .value(move || draft_ipv4.get())
                                        .on_change(move |v: &str| draft_ipv4.set(v.to_owned()))
                                        .placeholder("10.0.4.55")
                                        .app_class("font-mono")
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .border_1()
                                        .border_color(palette::field_border())
                                        .bg(palette::card_inset_bg())
                                        .rounded(px(7.0))
                                        .text_color(palette::text_primary()),
                                )),
                            )
                            .child(
                                view().w(px(96.0)).child(form_field(
                                    "Port",
                                    input("SSH port")
                                        .test_id("prefs-new-machine-port")
                                        .value(move || draft_port.get())
                                        .on_change(move |v: &str| draft_port.set(v.to_owned()))
                                        .placeholder("22")
                                        .app_class("font-mono")
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .border_1()
                                        .border_color(palette::field_border())
                                        .bg(palette::card_inset_bg())
                                        .rounded(px(7.0))
                                        .text_color(palette::text_primary()),
                                )),
                            )
                            .child(
                                view().flex_1().child(form_field(
                                    "SSH user",
                                    input("SSH user")
                                        .test_id("prefs-new-machine-user")
                                        .value(move || draft_user.get())
                                        .on_change(move |v: &str| draft_user.set(v.to_owned()))
                                        .placeholder("bruk")
                                        .app_class("font-mono")
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .border_1()
                                        .border_color(palette::field_border())
                                        .bg(palette::card_inset_bg())
                                        .rounded(px(7.0))
                                        .text_color(palette::text_primary()),
                                )),
                            ),
                    )
                    .child(form_field(
                        "Platform",
                        nsh_base::radio_group()
                            .axis(nsh_core::geometry::Axis::Horizontal)
                            .accessibility_label("Platform")
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(machine_platform_option(
                                MachinePlatform::Linux,
                                draft_platform,
                            ))
                            .child(machine_platform_option(
                                MachinePlatform::Mac,
                                draft_platform,
                            ))
                            .child(machine_platform_option(
                                MachinePlatform::Windows,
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
                                trigger.focus();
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
    draft_platform: Signal<MachinePlatform>,
) -> impl IntoElement {
    let selected = move || draft_platform.get() == platform;
    nsh_base::radio()
        .focus_visible(focus_ring)
        .accessibility_label(platform.display_name())
        .checked(selected)
        .test_id(&format!(
            "prefs-new-machine-platform-{}",
            platform.short_badge()
        ))
        .on_change(move |_: &bool| draft_platform.set(platform))
        .px(px(10.0))
        .py(px(5.0))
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
        .child(
            text(platform.display_name())
                .text_size(px(12.0))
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

fn machine_prefs_detail_pane(
    machine: MachineRecord,
    bruk_schema: u32,
    active_editor: Signal<Option<MachinePrefsEditor>>,
    draft_text: Signal<String>,
    add_machine: ElementRef,
) -> impl IntoElement {
    let id = machine.id;
    let is_local = machine.is_local;
    let editor = active_editor.get();

    let is_changing_user = editor == Some(MachinePrefsEditor::ChangeUser(id));
    let is_editing_jump_host = editor == Some(MachinePrefsEditor::EditJumpHost(id));
    let is_showing_host_key = editor == Some(MachinePrefsEditor::ShowHostKey(id));
    let is_changing_ssh_key = editor == Some(MachinePrefsEditor::ChangeSshKey(id));
    let is_changing_core_updates = editor == Some(MachinePrefsEditor::ChangeCoreUpdates(id));
    let is_changing_sessions = editor == Some(MachinePrefsEditor::ChangeSessionsAtOnce(id));
    let is_editing_projects = editor == Some(MachinePrefsEditor::EditProjects(id));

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
                    "SSH username",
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
                    "Jump host",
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
                            text(|| {
                                store::selected_prefs_machine()
                                    .map_or("", |m| m.core_update_policy.label())
                            })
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
            move || core_update_policy_picker(id),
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
    let claude_row = view().gap(px(8.0)).px(px(16.0)).py(px(10.0)).child(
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
                    if claude_signed_in {
                        confirm_machine_signout(
                            id,
                            MachineAgentKind::ClaudeCode,
                            &machine_name_for_claude,
                            active_editor,
                        );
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
    );

    let codex_row = view().gap(px(8.0)).px(px(16.0)).py(px(10.0)).child(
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
                    if codex_signed_in {
                        confirm_machine_signout(
                            id,
                            MachineAgentKind::Codex,
                            &machine_name_for_codex,
                            active_editor,
                        );
                    } else {
                        active_editor.set(None);
                        store::set_prefs_machine_agent_signed_in(id, MachineAgentKind::Codex, true);
                    }
                },
            )),
    );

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
                                text(|| {
                                    store::selected_prefs_machine()
                                        .map(|m| m.allowed_projects_summary())
                                        .unwrap_or_default()
                                })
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
            move || machine_projects_editor(id),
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
        container = container.child(
            view().items_start().child(
                button()
                    .test_id("prefs-machine-remove")
                    .accessibility_label("Remove Machine...")
                    .on_press(move || {
                        confirm_destructive(
                            format!("Remove '{machine_name_for_remove}' from Bruk?"),
                            "Sessions on the host will keep running.",
                            "Remove Machine",
                            move || {
                                if store::remove_prefs_machine(id) {
                                    active_editor.set(None);
                                    add_machine.focus();
                                }
                            },
                        );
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
        );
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

    let choices = KEY_PRESETS
        .iter()
        .map(|&(name, kind, _)| nsh_base::SelectItem::new(name, format!("{name} · {kind}")))
        .collect();
    let presets = factory_ui_common::controls::choice_select(
        "SSH key preset",
        "Choose an SSH key…",
        choices,
        move || Some(SharedString::from(draft_key.get())),
    )
    .test_id("prefs-machine-ssh-preset")
    .on_change(move |value: &Option<SharedString>| {
        if let Some(&(name, kind, fingerprint)) = KEY_PRESETS
            .iter()
            .find(|&&(key, _, _)| Some(key) == value.as_deref())
            && store::update_prefs_machine_ssh_key(machine_id, name, kind, fingerprint)
        {
            active_editor.try_set(None);
        }
    });
    view()
        .pt(px(4.0))
        .gap(px(8.0))
        .child(presets)
        .child(inline_single_field_editor(
            "SSH key label",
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

fn core_update_policy_picker(machine_id: u64) -> impl IntoElement {
    let mut options = nsh_base::radio_group()
        .axis(nsh_core::geometry::Axis::Vertical)
        .accessibility_label("Core updates")
        .pt(px(4.0))
        .gap(px(6.0));
    let policy = computed(|| store::selected_prefs_machine().map(|m| m.core_update_policy));
    for &policy_val in CoreUpdatePolicy::ALL {
        let selected = move || policy.get() == Some(policy_val);
        let test_id = match policy_val {
            CoreUpdatePolicy::SuggestAskFirst => "prefs-machine-core-policy-suggest",
            CoreUpdatePolicy::AutoWhenBehind => "prefs-machine-core-policy-auto",
            CoreUpdatePolicy::ManualOnly => "prefs-machine-core-policy-manual",
        };
        options = options.child(
            nsh_base::radio()
                .focus_visible(focus_ring)
                .accessibility_label(policy_val.label())
                .checked(selected)
                .test_id(test_id)
                .on_change(move |_: &bool| {
                    store::set_prefs_machine_core_update_policy(machine_id, policy_val);
                })
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(7.0))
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
                        palette::card_inset_bg()
                    }
                })
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text(policy_val.label())
                        .text_size(px(12.0))
                        .style_when(selected, |s| s.font_weight(FontWeight::SEMIBOLD))
                        .text_color(move || {
                            if selected() {
                                palette::link_blue()
                            } else {
                                palette::text_primary()
                            }
                        }),
                )
                .child(when(selected, || icons::check(palette::link_blue()))),
        );
    }
    options
}

fn confirm_machine_signout(
    machine_id: u64,
    agent: MachineAgentKind,
    machine_name: &str,
    active_editor: Signal<Option<MachinePrefsEditor>>,
) {
    confirm_destructive(
        format!("Sign out of {} on {machine_name}?", agent.label()),
        "This signs out only Bruk's isolated configuration on this machine.",
        "Sign Out",
        move || {
            store::set_prefs_machine_agent_signed_in(machine_id, agent, false);
            active_editor.set(None);
        },
    );
}

fn sessions_limit_editor(
    machine_id: u64,
    draft_sessions: Signal<String>,
    active_editor: Signal<Option<MachinePrefsEditor>>,
) -> impl IntoElement {
    let limit = computed(move || draft_sessions.get().parse::<f64>().ok());
    let submit = move || {
        if store::update_prefs_machine_max_sessions(machine_id, &draft_sessions.get_untracked()) {
            active_editor.set(None);
        }
    };
    view()
        .pt(px(4.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(
            number_input("Maximum sessions")
                .test_id("prefs-machine-sessions-limit")
                // Preserve invalid typed drafts through blur/submit so Save can
                // report the error instead of silently saving a different value.
                .min(move || limit.get().map_or(1.0, |n| n.min(1.0)))
                .max(move || limit.get().map_or(32.0, |n| n.max(32.0)))
                .placeholder("1 to 32")
                .value(move || limit.get())
                .on_change(move |n: &Option<f64>| {
                    draft_sessions.set(n.map(|n| n.to_string()).unwrap_or_default());
                })
                .on_submit(move |_: &Option<f64>| submit()),
        )
        .child(secondary_button("Cancel", move || {
            store::clear_preferences_messages();
            active_editor.set(None);
        }))
        .child(primary_button("Save Limit", submit))
}

fn machine_projects_editor(machine_id: u64) -> impl IntoElement {
    let allowed = computed(|| {
        store::selected_prefs_machine()
            .map(|m| m.allowed_projects)
            .unwrap_or_default()
    });
    let mut row = view().flex_row().flex_wrap().gap(px(8.0)).pt(px(4.0));
    for project in store::available_machine_project_names() {
        let slug = slugify(&project);
        let name = project.clone();
        let checked = computed(move || allowed.with(|names| names.contains(&name)));
        let toggle = project.clone();
        row = row.child(
            factory_ui_common::controls::checkbox(
                move || checked.get(),
                move || {
                    store::toggle_prefs_machine_project(machine_id, &toggle);
                },
            )
            .test_id(&format!("prefs-machine-project-{slug}"))
            .accessibility_label(format!("Allow project {project}"))
            .max_w(relative(1.0))
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(7.0))
            .child(
                text(project)
                    .shrink_and_truncate_middle()
                    .text_size(px(12.0))
                    .text_color(palette::text_primary()),
            ),
        );
    }
    row
}

fn secondary_button_id(
    test_id: &str,
    label: &'static str,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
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

mod artifacts;
mod tool_output;

fn advanced_tab(surface: Signal<Size<Points>>) -> impl IntoElement {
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
            }))
            .child(
                grouped_card("Diagnostics & Worktrees")
                    .child(card_divider())
                    .child(dynamic(|| toggle_row(
                        "Keep failed git worktrees",
                        "Keep a failed or stopped run's worktree for inspection. When off, it's removed unless it has uncommitted changes.",
                        store::preferences().advanced.keep_worktrees_on_failure,
                        store::toggle_keep_worktrees_on_failure,
                    )))
                    .child(card_divider())
                    .child(setting_row(
                        "Log retention",
                        "Days to keep full tool results and edits after a run succeeds, fails or stops. Previews, final diffs and Retry Step stay. Bruk also checks old run folders at startup and keeps worktrees with uncommitted changes.",
                        integer_setting(
                            "Log retention in days",
                            || store::preferences().advanced.log_retention_days,
                            7..=365,
                            7,
                            store::step_log_retention_days,
                        ).suffix(text("days").pr(px(4.0)).text_size(px(11.5)).text_color(palette::text_muted())),
                    ))
            )
            .child(artifacts::card())
            .child(tool_output::card())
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
            .child(reset_bruk_card(surface)),
    )
}

/// Resetting all of Bruk, in a card of its own so it isn't taken for Reset Settings to Defaults
/// above it: the button, or once it's pressed, what goes and what stays, and whether to.
fn reset_bruk_card(surface: Signal<Size<Points>>) -> impl IntoElement {
    let trigger = element_ref();
    grouped_card("Start Over")
        .child(card_divider())
        .child(reset_bruk_row(trigger))
        .child(when(store::reset_confirming, move || {
            confirm_reset_bruk(trigger, surface)
        }))
}

fn reset_bruk_row(trigger: ElementRef) -> impl IntoElement {
    view()
        .child(setting_row(
            "Reset Bruk",
            "Deletes everything Bruk keeps: projects, chats, runs, settings, secrets and installed agents. Your repositories and worktrees stay. Bruk asks first.",
            button()
                .test_id("prefs-reset-bruk")
                .element_ref(&trigger)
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
fn confirm_reset_bruk(trigger: ElementRef, surface: Signal<Size<Points>>) -> impl IntoElement {
    let cancel = element_ref();
    let opened = signal(false);
    let title = format!("Reset {}? This can't be undone.", store::profile_title());
    let close = move || {
        if !store::reset_checking() {
            store::cancel_reset();
            trigger.focus();
        }
    };
    let places = store::reset_places();
    let (goes, stays) = places.as_ref().map(what_a_reset_does).unwrap_or_default();
    let afterwards = if places.is_some_and(|places| places.reopens) {
        "Runs, chats and agents still going are stopped first. Afterwards Bruk opens the same folder with a new, empty database."
    } else {
        "Runs, chats and agents still going are stopped first. Afterwards Bruk asks where to keep its data, as on a new install."
    };
    let scroller = element_ref();
    let details = view()
        .gap(px(12.0))
        .child(dynamic(move || store::reset_failure().map(|failure| reset_failure_notice(failure, scroller))))
        .child(store::audit::deletion_warning(None).map(|warning| {
            text(warning).test_id("prefs-reset-audit-warning")
                .role(AccessibilityRole::Alert)
                .text_size(px(12.5)).text_color(palette::destructive_text())
        }))
        .child(store::artifacts::access::status::deletion_warning(None).map(|warning| {
            text(warning).test_id("prefs-reset-archive-warning")
                .role(AccessibilityRole::Alert)
                .text_size(px(12.5)).text_color(palette::destructive_text())
        }))
        .child(reset_list("Deleted", "prefs-reset-bruk-goes", goes))
        .child(reset_list("Kept", "prefs-reset-bruk-stays", stays))
        .child(
            text("If you add a project again, the worktrees its runs left are cleaned up as usual, after the days set in Log retention.")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    let panel = view()
        .test_id("prefs-reset-bruk-panel")
        .w_full()
        .max_w(px(600.0))
        .flex_shrink(1.0)
        .rounded(px(12.0))
        .bg(palette::card_bg())
        .p(px(18.0))
        .gap(px(12.0))
        .child(
            text(title.clone())
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text(afterwards)
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        )
        .child(
            scroll()
                .element_ref(&scroller)
                .flex_shrink(1.0)
                .min_h(px(0.0))
                .child(details),
        )
        .child(reset_bruk_buttons(cancel, close));
    nsh_base::dialog()
        .label(title)
        .accessibility_description(afterwards)
        .animation(nsh_core::ModalAnimation::None)
        .close_on_escape(false)
        .on_cancel(close)
        .child(
            // NSH lays the dialog layer out at the main window size.
            // Constrain its contents to the Settings window that owns it.
            view()
                .style_with(move |s| {
                    let size = surface.get();
                    s.w(size.width).h(size.height)
                })
                .p(px(20.0))
                .items_center()
                .justify_center()
                .bg(rgba(0x00000055))
                .child(panel),
        )
        .on_layout(move |_: &Bounds<Points>| {
            if !opened.get_untracked() {
                opened.set(true);
                cancel.focus();
            }
        })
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
        "Local audit evidence and its delivery queue".to_owned(),
        "Local workflow artifacts and their version history".to_owned(),
        if profile.as_ref().is_some_and(|profile| profile.is_fresh()) {
            "Secrets Bruk and its modules keep in memory for this session".to_owned()
        } else {
            "The secrets Bruk and its modules keep in the Keychain for this database".to_owned()
        },
        format!("Local modules, their data, installed agents and Bruk-only logins in {modules}"),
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
        "Values in external vaults".to_owned(),
        "Copies you saved, files already delivered elsewhere and observations retained by OpenTelemetry backends".to_owned(),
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
fn reset_failure_notice(failure: store::ResetFailure, scroller: ElementRef) -> impl IntoElement {
    let mut notice = view()
        .on_layout(move |_: &Bounds<Points>| scroller.scroll_to(Point::default(), false))
        .p(px(12.0))
        .gap(px(6.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::destructive_text())
        .child(
            text(failure.message)
                .test_id("prefs-reset-bruk-failure")
                .role(AccessibilityRole::Alert)
                .accessibility_live_region(|| nsh_core::LiveRegion::Assertive)
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::destructive_text()),
        );
    for left in failure.left {
        notice = notice.child(reset_list_item(left));
    }
    notice
}

fn reset_bruk_buttons(cancel: ElementRef, close: impl Fn() + 'static) -> impl IntoElement {
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(
            secondary_button("Cancel", close)
                .element_ref(&cancel)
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
                    .text_color(palette::destructive_fg()),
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
                    input("SSH agent socket")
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
                        .border_color(palette::field_border())
                        .bg(palette::card_inset_bg())
                        .rounded(px(7.0))
                        .text_color(palette::text_primary()),
                )
                .child(secondary_button("Apply", move || {
                    apply(&draft.get_untracked());
                })),
        ));

    // Quick picks fill in the field; Apply still saves, so the path can be checked first.
    let sockets = factory_config::SSH_AGENT_PRESETS
        .iter()
        .map(|preset| {
            let label = if preset.is_installed() {
                format!("{} ✓", preset.label)
            } else {
                preset.label.to_owned()
            };
            nsh_base::SelectItem::new(preset.socket_path, label)
        })
        .collect();
    card = card.child(
        view().px(px(16.0)).pb(px(10.0)).items_start().child(
            factory_ui_common::controls::choice_select(
                "SSH agent preset",
                "Choose an SSH agent…",
                sockets,
                move || Some(SharedString::from(draft.get())),
            )
            .test_id("prefs-ssh-preset")
            .on_change(move |value: &Option<SharedString>| {
                if let Some(path) = value {
                    draft.set(path.to_string());
                }
            }),
        ),
    );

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
    view()
        .w(px(148.0))
        .max_w(relative(0.42))
        .flex_shrink_0()
        .child(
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
        factory_ui_common::controls::switch(a11y_label, checked, on_toggle),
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
                .role(AccessibilityRole::Alert)
                .accessibility_live_region(|| nsh_core::LiveRegion::Assertive)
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
