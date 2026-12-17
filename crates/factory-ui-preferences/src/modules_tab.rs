//! Settings › Modules. Built-ins and local packages share a list and manifest details.
//! A local package can be inspected, reviewed and removed before its first launch.
//! Only running modules supply a settings pane, drawn by the shared [`SettingsForm`].

mod artifacts;
mod packages;

use factory_config::PreferencesTab;
use factory_module_api::{Capability, ModuleManifest, definitions::DefinitionsManifest};
use factory_store::{self as store, ModuleInfo, ModulePane, ModulesPage, PackageStatus};
use factory_ui_common::controls::detail_tabs;
use factory_ui_common::settings_form::{
    SettingsForm, SettingsFormState, card, card_divider, row_label, secondary_button, switch,
    value_row,
};
use factory_ui_kit::{
    long_text::{TextInRow, wrapping_mono_block},
    palette,
};
use nsh_core::prelude::*;

/// A module's id as test ids carry it: its dots as dashes.
fn slug(module: &str) -> String {
    module.replace('.', "-")
}

fn id(module: &str, part: &str) -> String {
    format!("prefs-module-{}-{part}", slug(module))
}

/// Sidebar entries come from installed manifests. Only Modules can review new
/// or expanded access. An approved but disabled module can be turned back on here.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct SettingsEntry {
    pub id: String,
    pub name: String,
    pub section: PreferencesTab,
    revision: Option<u64>,
}

impl SettingsEntry {
    pub fn for_module(page: &ModulesPage, module: &ModuleInfo) -> Option<Self> {
        let package = packages::find(page, module);
        if page.unavailable.is_some()
            || !module.has_settings_pane()
            || package.is_some_and(|p| packages::switch_state(p).is_none())
        {
            return None;
        }
        Some(Self {
            id: module.manifest.id.to_string(),
            name: module.manifest.name.clone(),
            section: if module.manifest.contributions.exporter.is_some() {
                PreferencesTab::Telemetry
            } else {
                PreferencesTab::Modules
            },
            revision: package.map(|p| p.revision),
        })
    }

    pub fn open(&self) {
        store::set_preferences_page(self.section, Some(self.id.clone()));
    }
}

pub(super) fn settings_entries() -> Vec<SettingsEntry> {
    let page = store::modules_page();
    page.modules
        .iter()
        .filter_map(|module| SettingsEntry::for_module(&page, module))
        .collect()
}

/// The same controls as Modules, without the installation and manifest cards.
/// A new entry or package revision gets its own form drafts and scroll position.
pub(super) fn settings_page(entry: SettingsEntry) -> impl IntoElement {
    store::select_module(&entry.id);
    let form = SettingsFormState::new();
    scroll()
        .flex_1()
        .child(view().p(px(22.0)).child(dynamic(move || {
            let page = store::modules_page();
            let module = page
                .modules
                .iter()
                .find(|m| m.manifest.id.as_str() == entry.id)?;
            Some(module_detail(&page, module, form, false))
        })))
}

/// The Modules tab.
pub fn modules_tab() -> impl IntoElement {
    let builtin_form = SettingsFormState::new();
    store::ensure_modules_page();
    // Start each review at its header, even when switching from a long settings pane.
    // Ordinary form updates keep the same scroll position.
    let selection = computed(|| {
        let page = store::modules_page();
        page.selected_module().map(|module| {
            let id = &module.manifest.id;
            (
                id.clone(),
                packages::find(&page, module).map(|p| p.revision),
            )
        })
    });
    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(palette::canvas_bg())
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .flex_row()
                .gap(px(18.0))
                .px(px(22.0))
                .child(
                    scroll()
                        .w(px(236.0))
                        .max_w(relative(0.30))
                        .flex_shrink_0()
                        .child(
                            view()
                                .py(px(18.0))
                                .gap(px(10.0))
                                .child(modules_rail())
                                .child(dynamic(packages::invalid_packages)),
                        ),
                )
                .child(
                    view()
                        .role(AccessibilityRole::TabPanel)
                        .label("Module details")
                        .flex_1()
                        .min_w(px(0.0))
                        .child(dynamic(move || {
                            // A replacement may reuse a field ID for another purpose.
                            let form = match selection.get() {
                                Some((_, Some(_))) => SettingsFormState::new(),
                                _ => builtin_form,
                            };
                            scroll().flex_1().child(
                                view()
                                    .py(px(18.0))
                                    .child(dynamic(move || detail(&store::modules_page(), form))),
                            )
                        })),
                ),
        )
        .child(dynamic(packages::toolbar))
}

// --- The list ---------------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct ModuleRow {
    id: String,
    name: String,
    subtitle: String,
    selected: bool,
    enabled: bool,
}

fn module_rows() -> Vec<ModuleRow> {
    let page = store::modules_page();
    if page.unavailable.is_some() {
        return Vec::new();
    }
    let selected = page.selected_module().map(|m| &m.manifest.id);
    page.modules
        .iter()
        .map(|module| {
            let manifest = &module.manifest;
            let switching = page
                .panes
                .get(manifest.id.as_str())
                .is_some_and(|pane| pane.switching);
            let package = packages::find(&page, module);
            let state = if switching {
                if module.enabled {
                    "Turning off…"
                } else {
                    "Turning on…"
                }
            } else if let Some(package) = package {
                packages::status(package)
            } else if module.enabled {
                "On"
            } else {
                "Off"
            };
            ModuleRow {
                id: manifest.id.as_str().to_owned(),
                name: manifest.name.clone(),
                subtitle: if package.is_some() {
                    format!("Local · {state}")
                } else {
                    format!("v{} · {state}", manifest.version)
                },
                selected: selected == Some(&manifest.id),
                enabled: module.enabled,
            }
        })
        .collect()
}

fn modules_rail() -> impl IntoElement {
    // Keep the selected tab mounted while its settings load or the
    // switch updates its subtitle. A failed module has no selectable pane.
    let rows = computed(module_rows);
    let empty = computed(move || rows.with(Vec::is_empty));
    view()
        .test_id("prefs-modules-list")
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .p(px(10.0))
        .gap(px(4.0))
        .child(when(
            move || !empty.get(),
            move || {
                detail_tabs("Loaded modules").gap(px(4.0)).child(each(
                    move || rows.get(),
                    |row: &ModuleRow| row.id.clone(),
                    move |row, _| module_row(row),
                ))
            },
        ))
        .child(dynamic(module_notices))
}

fn module_notices() -> Vec<AnyElement> {
    let page = store::modules_page();
    let mut notices = Vec::new();
    if let Some(reason) = &page.unavailable {
        notices.push(rail_message("Modules", reason).into_element());
        if !page.loading {
            notices.push(
                view()
                    .px(px(6.0))
                    .pb(px(4.0))
                    .flex_row()
                    .child(
                        secondary_button("Try Again".to_owned(), store::load_modules_page)
                            .test_id("prefs-modules-reload"),
                    )
                    .into_element(),
            );
        }
        return notices;
    }
    if page.modules.is_empty() && page.failures.is_empty() {
        let message =
            "Modules that add agents, issue sources, workflow steps or settings will appear here.";
        notices.push(rail_message("No modules loaded", message).into_element());
    }
    for (n, (module_id, _)) in page.failures.into_iter().enumerate() {
        notices.push(
            view()
                .test_id(&format!("prefs-module-failed-{n}"))
                .px(px(8.0))
                .py(px(7.0))
                .gap(px(1.5))
                .child(
                    text(module_id.unwrap_or_else(|| "A module".to_owned()))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text("Didn’t load")
                        .text_size(px(11.5))
                        .text_color(palette::destructive_text()),
                )
                .into_element(),
        );
    }
    notices
}

fn rail_message(title: &str, body: &str) -> impl IntoElement {
    view()
        .px(px(6.0))
        .py(px(4.0))
        .gap(px(4.0))
        .child(
            text(title.to_owned())
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text(body.to_owned())
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
}

/// Two letters for a module's badge: `Cl` for Claude.
fn monogram(name: &str) -> String {
    let letters: String = name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .collect();
    let mut chars = letters.chars();
    match chars.next() {
        Some(first) => first
            .to_uppercase()
            .chain(chars.flat_map(char::to_lowercase))
            .collect(),
        None => "?".to_owned(),
    }
}

fn badge(name: &str, selected: bool, size: f32) -> impl IntoElement {
    view()
        .w(px(size))
        .h(px(size))
        .rounded(px(7.0))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .bg(if selected {
            palette::nav_active_badge_bg()
        } else {
            palette::provider_badge_bg()
        })
        .child(
            text(monogram(name))
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if selected {
                    palette::nav_active_fg()
                } else {
                    palette::text_primary()
                }),
        )
}

fn module_row(row: ReadSignal<ModuleRow>) -> impl IntoElement {
    let id = row.get_untracked().id;
    crate::preferences::rail_tab(
        move || row.with(|r| r.name.clone()),
        move || row.with(|r| r.selected),
    )
    .test_id(&format!("prefs-module-row-{}", slug(&id)))
    .accessibility_description(move || Some(row.with(|r| r.subtitle.clone()).into()))
    .on_press(move || store::select_module(&id))
    .child(dynamic(move || module_label(row.get())))
}

fn module_label(row: ModuleRow) -> impl IntoElement {
    let ModuleRow {
        name,
        subtitle,
        selected,
        enabled,
        ..
    } = row;
    let title_color = if selected {
        palette::nav_active_fg()
    } else if enabled {
        palette::text_primary()
    } else {
        palette::text_secondary()
    };
    let subtitle_color = if selected {
        palette::nav_active_muted_fg()
    } else {
        palette::text_muted()
    };
    view()
        .flex_row()
        .items_center()
        .gap(px(9.0))
        .child(badge(&name, selected, 28.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(1.5))
                .child(
                    text(name)
                        .shrink_and_truncate()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(title_color),
                )
                .child(
                    text(subtitle)
                        .shrink_and_truncate()
                        .text_size(px(11.5))
                        .text_color(subtitle_color),
                ),
        )
}

// --- The details ------------------------------------------------------------------------------

fn detail(page: &ModulesPage, form: SettingsFormState) -> AnyElement {
    if page.unavailable.is_some() {
        return view().into_element();
    }
    let Some(module) = page.selected_module() else {
        if let Some((module_id, error)) = page.failures.first() {
            return card("Didn\u{2019}t load")
                .child(card_divider())
                .child(value_row(
                    "Module",
                    module_id.clone().unwrap_or_else(|| "Unknown".to_owned()),
                    true,
                ))
                .child(card_divider())
                .child(value_row("Why", error.clone(), false))
                .into_element();
        }
        return view().into_element();
    };
    let mut column = module_detail(page, module, form, true);
    // Failed modules are listed too, so their reasons can be read.
    for (n, (failed_id, error)) in page.failures.iter().enumerate() {
        column = column.child(
            card("Didn\u{2019}t load")
                .test_id(&format!("prefs-module-failed-{n}-details"))
                .child(card_divider())
                .child(value_row(
                    "Module",
                    failed_id.clone().unwrap_or_else(|| "Unknown".to_owned()),
                    true,
                ))
                .child(card_divider())
                .child(value_row("Why", error.clone(), false)),
        );
    }
    column.into_element()
}

fn module_detail(
    page: &ModulesPage,
    module: &ModuleInfo,
    form: SettingsFormState,
    manage: bool,
) -> View {
    let package = packages::find(page, module);
    // The text and the approval callback must come from the same snapshot.
    let manifest = package.map_or(&module.manifest, |p| p.package.manifest());
    let module_id = manifest.id.as_str();
    let pane = page.pane(module_id);
    let busy = pane.switching || (package.is_some() && page.package_busy);
    let running = module.enabled && package.is_none_or(|p| p.running);
    let mut column = view()
        .gap(px(12.0))
        .child(header(manifest, module.enabled, package, busy));
    if let Some(package) = package {
        column = column.child(packages::status_message(package, busy));
    }
    if manage {
        column = column
            .child(about_card(manifest, package))
            .child(contributes_card(manifest, running.then_some(module)))
            .child(capabilities_card(
                module_id,
                "capabilities",
                "Requested access",
                &manifest.requested_access(),
            ));
        if let Some(package) = package {
            column = column.child(packages::management(package, busy));
        }
    }
    if package.is_none() && !module.enabled {
        column = column.child(
            text(format!(
                "{} is off. Turn it on to use its contributions again. Bruk keeps its settings.",
                manifest.name
            ))
            .test_id(&id(module_id, "off"))
            .text_size(px(12.0))
            .text_color(palette::text_muted()),
        );
    }
    if running && manifest.contributions.settings_pane {
        column = column.child(settings_pane(module_id, &pane, form, busy));
    }
    if manifest.contributions.artifact_exporter.is_some() {
        column = column.child(artifacts::panel(module_id, busy || pane.loading));
    }
    if let Some(error) = &pane.error {
        column = column.child(
            text(error.clone())
                .test_id(&id(module_id, "error"))
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::destructive_text()),
        );
    }
    if let Some(feedback) = &pane.feedback {
        column = column.child(
            text(feedback.clone())
                .test_id(&id(module_id, "feedback"))
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    }
    column
}

fn header(
    manifest: &ModuleManifest,
    enabled: bool,
    package: Option<&PackageStatus>,
    busy: bool,
) -> View {
    let module_id = manifest.id.as_str();
    let description = if !manifest.description.is_empty() {
        manifest.description.clone()
    } else if package.is_some() {
        "A local module in this profile.".to_owned()
    } else {
        "A module built into Bruk.".to_owned()
    };
    let header = view()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(badge(&manifest.name, false, 36.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(1.5))
                .child(
                    text(manifest.name.clone())
                        .text_size(px(15.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(description)
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        );
    let Some(enabled) = package.map_or(Some(enabled), packages::switch_state) else {
        return header;
    };
    let label = format!(
        "Turn {} {}",
        manifest.name,
        if enabled { "off" } else { "on" }
    );
    let toggle = module_id.to_owned();
    header.child(
        view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                text(if enabled { "On" } else { "Off" })
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_secondary()),
            )
            .child(
                switch(label, enabled, move || {
                    store::set_module_enabled(&toggle, !enabled)
                })
                .test_id(&id(module_id, "switch"))
                .disabled(busy),
            ),
    )
}

// Keep even a long, unbroken ID or version readable in the narrowest window.
fn identity_row(label: &str, value: &str) -> View {
    view()
        .flex_row()
        .items_start()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(9.0))
        .child(row_label(label))
        .child(
            view().flex_1().min_w(px(0.0)).child(wrapping_mono_block(
                0.0,
                [text(value.to_owned())
                    .text_size(px(12.5))
                    .text_color(palette::text_primary())],
            )),
        )
}

fn about_card(manifest: &ModuleManifest, package: Option<&PackageStatus>) -> impl IntoElement {
    let module_id = manifest.id.as_str();
    let mut card = card("About")
        .test_id(&id(module_id, "about"))
        .child(card_divider())
        .child(identity_row("Version", &manifest.version))
        .child(card_divider())
        .child(identity_row("Module ID", module_id))
        .child(card_divider())
        .child(value_row(
            "Module API",
            manifest.api_version.to_string(),
            true,
        ));
    if let Some(package) = package {
        card = card
            .child(card_divider())
            .child(packages::origin(package).test_id(&id(module_id, "origin")));
    }
    if let Some(author) = &manifest.author {
        card = card
            .child(card_divider())
            .child(value_row("Author", author.clone(), false));
    }
    if let Some(license) = &manifest.license {
        card = card
            .child(card_divider())
            .child(value_row("License", license.clone(), false));
    }
    if let Some(url) = manifest
        .homepage_url
        .clone()
        .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
    {
        let shown = url.clone();
        // An address too long for the row is cut in its middle, so its host and its end both
        // show.
        card = card.child(card_divider()).child(
            view()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .px(px(16.0))
                .py(px(11.0))
                .child(row_label("Website"))
                .child(
                    nsh_base::link()
                        .focus_visible(factory_ui_common::controls::focus_ring)
                        .test_id(&id(module_id, "homepage"))
                        .accessibility_label(shown.clone())
                        .href(url)
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .child(
                            text(shown)
                                .shrink_and_truncate_middle()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::link_blue()),
                        ),
                ),
        );
    }
    card
}

/// What a capability lets a module do, for people: a title and a detail.
fn capability_text(capability: &Capability) -> (String, String) {
    let (title, detail) = match capability {
        Capability::Process {
            allow_login_shell_path: true,
        } => (
            "Run programs",
            "Starts programs on this Mac, and reads your login shell\u{2019}s PATH to find them."
                .to_owned(),
        ),
        Capability::Process { .. } => ("Run programs", "Starts programs on this Mac.".to_owned()),
        Capability::Storage => (
            "Keep files",
            "In a folder of its own, in the Bruk folder\u{2019}s modules folder.".to_owned(),
        ),
        Capability::Network { hosts } if hosts.is_empty() => {
            ("Reach the network", "Any host.".to_owned())
        }
        Capability::Network { hosts } => ("Reach the network", hosts.join(", ")),
        Capability::Settings => (
            "Keep settings",
            "Its own settings, in Bruk\u{2019}s database.".to_owned(),
        ),
        Capability::AgentEnvironment => (
            "Read session environments",
            "A session\u{2019}s project variables and secrets, values included.".to_owned(),
        ),
        Capability::Notifications => (
            "Notify you",
            "macOS notifications and Inbox \u{203a} Setup items.".to_owned(),
        ),
        Capability::Secrets => (
            "Use secrets",
            "Keeps private credentials in Keychain. Modules that don’t provide secret stores can also read secrets you pick for them."
                .to_owned(),
        ),
        Capability::SecretProvider { operation } => {
            use factory_module_api::secret_provider::Operation;
            match operation {
                Operation::Stores => ("List secret stores", "Shows destinations and their availability without reading values.".into()),
                Operation::Read => ("Handle secret values", "This module handles plaintext for the items you choose. It cannot read other secrets through a picker.".into()),
                Operation::Find => ("Find vault items", "Receives your search or reference and returns item and field labels.".into()),
                Operation::Create => ("Create vault items", "Receives plaintext when you store a new secret here.".into()),
                Operation::Replace => ("Replace vault values", "Receives replacement values for items Bruk manages.".into()),
                Operation::Delete => ("Delete vault items", "Can delete a managed item after separate confirmation.".into()),
                Operation::Status => ("Check write outcomes", "May check an interrupted write without repeating it.".into()),
            }
        }
        Capability::ArtifactExport => (
            "Export workflow files",
            "Receives only separately approved inventory and file contents.".to_owned(),
        ),
        Capability::WorkspaceRead => (
            "See what Bruk shows",
            "The selected project, the open run with its steps, their output and its changes."
                .to_owned(),
        ),
        other => return (other.name().to_owned(), String::new()),
    };
    (title.to_owned(), detail)
}

fn capabilities_card(
    module_id: &str,
    part: &str,
    title: &str,
    capabilities: &[Capability],
) -> View {
    let mut card = card(title).test_id(&id(module_id, part));
    if capabilities.is_empty() {
        return card
            .child(card_divider())
            .child(muted_row("This module requests no Bruk services."));
    }
    for capability in capabilities {
        let (title, detail) = capability_text(capability);
        let detail = text(detail)
            .text_size(px(12.5))
            .text_color(palette::text_primary());
        let description = if matches!(capability, Capability::Network { hosts } if !hosts.is_empty())
        {
            wrapping_mono_block(0.0, [detail]).into_element()
        } else {
            detail.into_element()
        };
        card = card.child(card_divider()).child(
            view()
                .flex_row()
                .items_start()
                .gap(px(12.0))
                .px(px(16.0))
                .py(px(9.0))
                .child(row_label(&title))
                .child(view().flex_1().min_w(px(0.0)).child(description)),
        );
    }
    card
}

fn contributes_card(manifest: &ModuleManifest, running: Option<&ModuleInfo>) -> impl IntoElement {
    let mut card = card("Contributes").test_id(&id(manifest.id.as_str(), "contributes"));
    let agents: Vec<String> = manifest
        .contributions
        .agent_providers
        .iter()
        .map(|agent| {
            let Some(module) = running else {
                return agent.to_string();
            };
            module
                .agents
                .iter()
                .find(|descriptor| descriptor.id == *agent)
                .map_or_else(
                    || store::agent_label(agent),
                    |descriptor| descriptor.name.clone(),
                )
        })
        .collect();
    let mut any = false;
    if !agents.is_empty() {
        any = true;
        card = card.child(card_divider()).child(value_row(
            if agents.len() == 1 { "Agent" } else { "Agents" },
            agents.join(", "),
            false,
        ));
    }
    if manifest.contributions.settings_pane {
        any = true;
        card = card.child(card_divider()).child(value_row(
            "Settings",
            "A settings pane, here".to_owned(),
            false,
        ));
    }
    if !manifest.contributions.themes.is_empty() {
        any = true;
        let names: Vec<_> = manifest
            .contributions
            .themes
            .iter()
            .map(|t| t.title.as_str())
            .collect();
        card = card
            .child(card_divider())
            .child(value_row("Color themes", names.join(", "), false));
    }
    if let Some(definitions) = definitions_summary(&manifest.contributions.definitions) {
        any = true;
        card = card
            .child(card_divider())
            .child(value_row("Definitions", definitions, false));
    }
    if !manifest.contributions.issue_sources.is_empty() {
        any = true;
        // Named as Project Settings › Issues & intake names them, while the module is on.
        let sources: Vec<String> = manifest
            .contributions
            .issue_sources
            .iter()
            .map(|id| {
                running
                    .and_then(|_| store::issue_source(id.as_str()))
                    .map_or_else(|| id.to_string(), |source| source.descriptor.name)
            })
            .collect();
        card = card.child(card_divider()).child(value_row(
            if sources.len() == 1 {
                "Issue source"
            } else {
                "Issue sources"
            },
            sources.join(", "),
            false,
        ));
    }
    if !manifest.contributions.step_types.is_empty() {
        any = true;
        // Named as the Workflow Editor's palette names them, while the module is on.
        let step_types: Vec<String> = manifest
            .contributions
            .step_types
            .iter()
            .map(|id| {
                running
                    .and_then(|_| {
                        store::module_step_type(&factory_module_api::steps::step_type_uses(
                            &manifest.id,
                            id,
                        ))
                    })
                    .map_or_else(|| id.to_string(), |step_type| step_type.descriptor.title)
            })
            .collect();
        card = card.child(card_divider()).child(value_row(
            if step_types.len() == 1 {
                "Workflow step"
            } else {
                "Workflow steps"
            },
            step_types.join(", "),
            false,
        ));
    }
    let contributions = &manifest.contributions;
    if let Some(exporter) = contributions.artifact_exporter {
        any = true;
        let supported = if exporter.contents {
            "Inventory and optional file contents"
        } else {
            "Inventory only"
        };
        card = card.child(card_divider()).child(value_row(
            "Artifact export",
            supported.to_owned(),
            false,
        ));
    }
    if !contributions.commands.is_empty() {
        any = true;
        // With the shortcut Bruk kept for each, while the module is on.
        let commands: Vec<String> = contributions
            .commands
            .iter()
            .map(|command| {
                let reference =
                    factory_module_api::commands::command_ref(&manifest.id, &command.id);
                match running
                    .and_then(|_| store::module_command(&reference))
                    .and_then(|kept| kept.shortcut_label())
                {
                    Some(shortcut) => format!("{} ({shortcut})", command.title),
                    None => command.title.clone(),
                }
            })
            .collect();
        card = card.child(card_divider()).child(value_row(
            if commands.len() == 1 {
                "Command"
            } else {
                "Commands"
            },
            commands.join(", "),
            false,
        ));
    }
    if let Some(chrome) = chrome_summary(manifest) {
        any = true;
        card = card
            .child(card_divider())
            .child(value_row("Window", chrome, false));
    }
    if !contributions.views.is_empty() {
        any = true;
        let titles: Vec<&str> = contributions
            .views
            .iter()
            .map(|view| view.title.as_str())
            .collect();
        card = card.child(card_divider()).child(value_row(
            if titles.len() == 1 { "View" } else { "Views" },
            titles.join(", "),
            false,
        ));
    }
    if let Some(places) = view_places_summary(manifest) {
        card = card
            .child(card_divider())
            .child(value_row("Shown in", places, false));
    }
    if !any {
        card = card
            .child(card_divider())
            .child(muted_row("Nothing Bruk shows yet."));
    }
    card
}

/// Where a module's views show besides status bar popovers
/// (`"Sidebar: Deploys · Run view: Coverage · Step inspector: Cost (agent tasks)"`), or `None` when
/// it puts them nowhere else.
fn view_places_summary(manifest: &ModuleManifest) -> Option<String> {
    let contributions = &manifest.contributions;
    let title = |view: &factory_module_api::ViewId| {
        contributions
            .view(view.as_str())
            .map_or_else(|| view.to_string(), |found| found.title.clone())
    };
    let mut parts = Vec::new();
    let sections: Vec<String> = contributions
        .sidebar_sections
        .iter()
        .map(|section| title(&section.view))
        .collect();
    if !sections.is_empty() {
        parts.push(format!("Sidebar: {}", sections.join(", ")));
    }
    let tabs: Vec<String> = contributions
        .run_tabs
        .iter()
        .map(|tab| title(&tab.view))
        .collect();
    if !tabs.is_empty() {
        parts.push(format!("Run view: {}", tabs.join(", ")));
    }
    let panels: Vec<String> = contributions
        .inspector_panels
        .iter()
        .map(|panel| {
            if panel.step_kinds.is_empty() {
                return format!("{} (every step)", title(&panel.view));
            }
            let kinds: Vec<String> = panel.step_kinds.iter().map(step_kind_label).collect();
            format!("{} ({})", title(&panel.view), kinds.join(", "))
        })
        .collect();
    if !panels.is_empty() {
        parts.push(format!("Step inspector: {}", panels.join(", ")));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// A kind of step as people would name a group of them (`"agent tasks"`), a module's step type by
/// its title while its module is on.
fn step_kind_label(kind: &factory_module_api::steps::StepKind) -> String {
    use factory_module_api::steps::StepKind;
    match kind {
        StepKind::AgentTask => "agent tasks".to_owned(),
        StepKind::ShellCommand => "shell commands".to_owned(),
        StepKind::ApprovalGate => "approval gates".to_owned(),
        StepKind::Composite => "composites".to_owned(),
        StepKind::Loop => "loops".to_owned(),
        StepKind::CommentOnIssue => "issue comments".to_owned(),
        StepKind::SetIssueStatus => "issue status changes".to_owned(),
        StepKind::Fail => "fail steps".to_owned(),
        other => {
            let uses = other.to_string();
            store::module_step_type(&uses).map_or(uses, |step_type| step_type.descriptor.title)
        }
    }
}

/// Where a module's menu items, toolbar items and status bar items go
/// (`"Project menu: Sync Deploy Status · Toolbar: Deploys · Status bar: Deploys OK"`), or `None`
/// when it adds none.
fn chrome_summary(manifest: &ModuleManifest) -> Option<String> {
    let contributions = &manifest.contributions;
    let mut parts: Vec<String> = factory_module_api::commands::ModuleMenu::ALL
        .into_iter()
        .filter_map(|menu| {
            let items: Vec<String> = contributions
                .menu_items
                .iter()
                .filter(|item| item.menu == menu)
                .map(|item| {
                    item.title.clone().unwrap_or_else(|| {
                        contributions.command(item.command.as_str()).map_or_else(
                            || item.command.to_string(),
                            |command| command.title.clone(),
                        )
                    })
                })
                .collect();
            (!items.is_empty()).then(|| format!("{} menu: {}", menu.title(), items.join(", ")))
        })
        .collect();
    if !contributions.toolbar_items.is_empty() {
        let titles: Vec<&str> = contributions
            .toolbar_items
            .iter()
            .map(|item| item.title.as_str())
            .collect();
        parts.push(format!("Toolbar: {}", titles.join(", ")));
    }
    if !contributions.statusbar_items.is_empty() {
        let texts: Vec<&str> = contributions
            .statusbar_items
            .iter()
            .map(|item| item.text.as_str())
            .collect();
        parts.push(format!("Status bar: {}", texts.join(", ")));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// What a module's `definitions` add to every project's catalog, kind by kind
/// (`"Agents: security-reviewer · Composites: two-model-review"`), or `None` when it adds none.
fn definitions_summary(definitions: &DefinitionsManifest) -> Option<String> {
    let parts: Vec<String> = [
        ("Agents", &definitions.agents),
        ("Composites", &definitions.composites),
        ("Workflows", &definitions.workflows),
        ("Skills", &definitions.skills),
    ]
    .into_iter()
    .filter(|(_, ids)| !ids.is_empty())
    .map(|(label, ids)| format!("{label}: {}", ids.join(", ")))
    .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn muted_row(message: &str) -> impl IntoElement {
    view().px(px(16.0)).py(px(11.0)).child(
        text(message.to_owned())
            .text_size(px(12.5))
            .text_color(palette::text_muted()),
    )
}

fn settings_pane(
    module_id: &str,
    pane: &ModulePane,
    form: SettingsFormState,
    busy: bool,
) -> AnyElement {
    let Some(schema) = pane.schema.clone().filter(|schema| !schema.is_empty()) else {
        if pane.loading {
            return text("Loading its settings\u{2026}")
                .test_id(&id(module_id, "setting-loading"))
                .text_size(px(12.5))
                .text_color(palette::text_muted())
                .into_element();
        }
        return view().into_element();
    };
    let change = module_id.to_owned();
    let submit = pane.submission(module_id);
    let private = submit.clone();
    SettingsForm::new(id(module_id, "setting"), schema, pane.values.clone(), form)
        .problems(pane.problems.clone())
        .action_running(pane.action_running.clone())
        .disabled(busy || pane.loading || pane.action_running.is_some())
        .on_private_action(move |id, input| private(id, Some(input)))
        .secret_choices(store::pickable_secrets())
        .on_manage_secrets(|| store::open_preferences_tab(PreferencesTab::Secrets))
        .on_change(move |field, value| store::set_module_setting(&change, field, value))
        .on_action(move |id| submit(id, None))
        .render()
}
