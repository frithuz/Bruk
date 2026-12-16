//! The settings page of an agent, from its agent module (BRUK-67).
//!
//! Everything on it comes from the module, through the module host: the installed version and
//! updates, the sign-in, the settings (drawn by the shared [`SettingsForm`]) and the module's
//! caveats. Nothing here knows which agent it is showing, so a new agent module gets its page
//! without any UI code of its own.
//!
//! Test ids start with `prefs-<agent>-module-`; the settings form's start with
//! `prefs-<agent>-setting-`.

use std::collections::BTreeMap;

use factory_module_api::agent::{AccountRef, LoginOwnership};
use factory_module_api::{
    ProgressReport, ProgressUnit,
    agent::{
        AgentCapabilities, AuthMethod, AuthMethodKind, AuthStatus, DownloadPreview, InstallRequest,
        InstallStatus,
    },
    settings::{FieldProblem, Notice, SettingsMap, SettingsSchema},
};
use factory_store::{self as store, AgentModulePage, InstallActivity, SignInActivity};
use factory_ui_common::confirmation::confirm_destructive;
use factory_ui_common::controls::input;
use factory_ui_common::settings_form::{
    SettingsForm, SettingsFormState, card, card_divider, notice_banner, primary_button,
    secondary_button, value_row,
};
use factory_ui_kit::{long_text::TextInRow, palette};
use nsh_core::prelude::*;

/// What the page keeps between redraws: text being typed. Create it
/// once, outside anything drawn again.
#[derive(Clone, Copy)]
pub struct AgentModulePageUi {
    form: SettingsFormState,
    api_keys: Signal<BTreeMap<String, String>>,
    /// The version typed to install, by agent.
    versions: Signal<BTreeMap<String, String>>,
}

impl AgentModulePageUi {
    pub fn new() -> Self {
        Self {
            form: SettingsFormState::new(),
            api_keys: signal(BTreeMap::new()),
            versions: signal(BTreeMap::new()),
        }
    }
}

impl Default for AgentModulePageUi {
    fn default() -> Self {
        Self::new()
    }
}

fn id(provider: &AccountRef, rest: &str) -> String {
    format!("prefs-{}-module-{rest}", provider.provider().as_str())
}

/// One line saying whether the agent is ready, for the page's header.
pub fn readiness(page: &AgentModulePage) -> (String, bool) {
    let Some(status) = &page.status else {
        return (
            if page.checking_status || page.loading {
                "Checking\u{2026}".to_owned()
            } else {
                String::new()
            },
            false,
        );
    };
    if page
        .install
        .as_ref()
        .is_some_and(|install| !install.checking)
    {
        return ("Installing\u{2026}".to_owned(), false);
    }
    if status.install.usable_version().is_none() {
        return ("Not installed".to_owned(), false);
    }
    if page.sign_in.is_some() {
        return ("Signing in\u{2026}".to_owned(), false);
    }
    match &status.auth {
        AuthStatus::SignedIn { .. } => ("Ready".to_owned(), true),
        AuthStatus::SignedOut { .. } => ("Not signed in".to_owned(), false),
        _ => ("Sign-in unknown".to_owned(), false),
    }
}

/// The page of `provider`'s agent module.
///
/// Each part of it is drawn again only when what it shows changes. A check landing (the one Bruk
/// runs at launch, the one the page asks for as it opens, Check Again) or a setting saved draws
/// again only the parts it changed, so it doesn't swap out the buttons and fields of the others
/// while people press or type in them.
pub fn agent_module_page(provider: AccountRef, ui: AgentModulePageUi) -> impl IntoElement {
    store::ensure_agent_module_page(&provider);
    let shown = page_part(&provider, PageShown::of);
    dynamic(move || match shown.get() {
        PageShown::Unavailable { reason, loading } => unavailable_card(&provider, reason, loading),
        PageShown::Loading(name) => text(format!("Loading {name}\u{2019}s settings\u{2026}"))
            .test_id(&id(&provider, "loading"))
            .text_size(px(12.5))
            .text_color(palette::text_muted())
            .into_element(),
        PageShown::Ready => page_body(&provider, ui),
    })
}

/// What `of` takes from `provider`'s page, kept up to date: what reads it is drawn again only
/// when that changes, not with every change to the page.
fn page_part<T: PartialEq + 'static>(
    provider: &AccountRef,
    of: impl Fn(&AgentModulePage, &AccountRef) -> T + 'static,
) -> Memo<T> {
    let provider = provider.clone();
    computed(move || of(&store::agent_module_page(&provider), &provider))
}

/// Which page shows: why there is none, that it's being read, or the page itself.
#[derive(Debug, Clone, PartialEq)]
enum PageShown {
    Unavailable { reason: String, loading: bool },
    Loading(String),
    Ready,
}

impl PageShown {
    fn of(page: &AgentModulePage, provider: &AccountRef) -> Self {
        if let Some(reason) = &page.unavailable {
            return Self::Unavailable {
                reason: reason.clone(),
                loading: page.loading,
            };
        }
        if page.descriptor.is_none() {
            return Self::Loading(page.name(provider.provider()));
        }
        Self::Ready
    }
}

/// Why the page can't be shown, with Try Again unless it is being read.
fn unavailable_card(provider: &AccountRef, reason: String, loading: bool) -> AnyElement {
    let mut body = card("Agent module")
        .test_id(&id(provider, "unavailable"))
        .child(card_divider())
        .child(
            view().px(px(16.0)).py(px(12.0)).child(
                text(reason)
                    .text_size(px(12.5))
                    .text_color(palette::text_secondary()),
            ),
        );
    if !loading {
        body = body.child(
            view().px(px(16.0)).pb(px(12.0)).flex_row().child(
                secondary_button("Try Again".to_owned(), {
                    let provider = provider.clone();
                    move || store::load_agent_module_page(&provider)
                })
                .test_id(&id(provider, "reload")),
            ),
        );
    }
    body.into_element()
}

/// The page once its module has said who the agent is: its warnings, installation, account,
/// settings and caveats, and what the last thing done on it said, each drawn on its own.
fn page_body(provider: &AccountRef, ui: AgentModulePageUi) -> AnyElement {
    let warnings = page_part(provider, |page, _| {
        page.status
            .as_ref()
            .map(|status| status.warnings.clone())
            .unwrap_or_default()
    });
    let install = page_part(provider, InstallShown::of);
    let account = page_part(provider, AccountShown::of);
    let form = page_part(provider, FormShown::of);
    let caveats = page_part(provider, |page, _| {
        page.descriptor
            .as_ref()
            .map(|descriptor| descriptor.caveats.clone())
            .unwrap_or_default()
    });
    let error = page_part(provider, |page, _| page.error.clone());
    let feedback = page_part(provider, |page, _| page.feedback.clone());
    view()
        .gap(px(14.0))
        .child(dynamic({
            let provider = provider.clone();
            move || {
                warnings.with(|warnings| {
                    warnings
                        .iter()
                        .map(|warning| {
                            notice_banner(
                                warning,
                                &id(&provider, &format!("warning-{}", warning.id)),
                            )
                            .into_element()
                        })
                        .collect::<Vec<_>>()
                })
            }
        }))
        .child(dynamic({
            let provider = provider.clone();
            move || install.with(|shown| install_card(&provider, shown, ui))
        }))
        .child(dynamic({
            let provider = provider.clone();
            move || account.with(|shown| account_card(&provider, shown, ui))
        }))
        .child(dynamic({
            let provider = provider.clone();
            move || settings_form(&provider, form.get(), ui)
        }))
        .child(dynamic({
            let provider = provider.clone();
            move || caveats.with(|caveats| caveats_card(&provider, caveats))
        }))
        .child(dynamic({
            let provider = provider.clone();
            move || {
                error.get().map(|error| {
                    text(error)
                        .test_id(&id(&provider, "error"))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::destructive_text())
                })
            }
        }))
        .child(dynamic({
            let provider = provider.clone();
            move || {
                feedback.get().map(|feedback| {
                    text(feedback)
                        .test_id(&id(&provider, "feedback"))
                        .text_size(px(12.0))
                        .text_color(palette::text_muted())
                })
            }
        }))
        .into_element()
}

/// What the agent can do, as its module says.
fn capabilities(page: &AgentModulePage) -> AgentCapabilities {
    page.descriptor
        .as_ref()
        .map(|descriptor| descriptor.capabilities.clone())
        .unwrap_or_default()
}

/// What the page's settings form shows.
#[derive(Debug, Clone, PartialEq)]
struct FormShown {
    schema: Option<SettingsSchema>,
    values: SettingsMap,
    problems: Vec<FieldProblem>,
    hints: BTreeMap<String, String>,
    action_running: Option<String>,
}

impl FormShown {
    fn of(page: &AgentModulePage, provider: &AccountRef) -> Self {
        Self {
            schema: page.schema.clone(),
            values: page.values.clone(),
            problems: page.problems.clone(),
            hints: page.hints(provider.provider()),
            action_running: page.action_running.clone(),
        }
    }
}

/// The module's settings, when it has any.
fn settings_form(
    provider: &AccountRef,
    shown: FormShown,
    ui: AgentModulePageUi,
) -> Option<AnyElement> {
    let schema = shown.schema.filter(|schema| !schema.is_empty())?;
    Some(
        SettingsForm::new(
            format!("prefs-{}-setting", provider.id()),
            schema,
            shown.values,
            ui.form,
        )
        .problems(shown.problems)
        .hints(shown.hints)
        .action_running(shown.action_running)
        .secret_choices(store::pickable_secrets())
        .on_manage_secrets(|| store::open_preferences_tab(factory_config::PreferencesTab::Secrets))
        .on_change({
            let provider = provider.clone();
            move |field, value| store::set_agent_module_setting(&provider, field, value)
        })
        .on_action({
            let provider = provider.clone();
            move |action| store::run_agent_module_action(&provider, action)
        })
        .render()
        .into_element(),
    )
}

/// The module's caveats, when it has any.
fn caveats_card(provider: &AccountRef, caveats: &[Notice]) -> Option<View> {
    if caveats.is_empty() {
        return None;
    }
    let mut card = card("Good to know").test_id(&id(provider, "caveats"));
    for caveat in caveats {
        card = card
            .child(card_divider())
            .child(view().px(px(12.0)).py(px(10.0)).child(notice_banner(
                caveat,
                &id(provider, &format!("caveat-{}", caveat.id)),
            )));
    }
    Some(card)
}

// --- Installation --------------------------------------------------------------------------

/// What the Installation card shows.
#[derive(Debug, Clone, PartialEq)]
struct InstallShown {
    install: Option<InstallActivity>,
    /// What the last check found.
    status: Option<InstallStatus>,
    /// No check has answered yet, and one is running.
    checking: bool,
    capabilities: AgentCapabilities,
    name: String,
}

impl InstallShown {
    fn of(page: &AgentModulePage, provider: &AccountRef) -> Self {
        Self {
            install: page.install.clone(),
            status: page.status.as_ref().map(|status| status.install.clone()),
            checking: page.status.is_none() && page.checking_status,
            capabilities: capabilities(page),
            name: page.name(provider.provider()),
        }
    }
}

fn install_card(provider: &AccountRef, shown: &InstallShown, ui: AgentModulePageUi) -> View {
    let (capabilities, name) = (&shown.capabilities, shown.name.as_str());
    let with_version_choice = |card: View| {
        if capabilities.supports_version_choice {
            card.child(card_divider())
                .child(version_choice(provider, name, ui))
        } else {
            card
        }
    };
    let card = card("Installation")
        .test_id(&id(provider, "install"))
        .child(card_divider());
    if let Some(activity) = &shown.install {
        return card.child(install_progress(provider, activity, None));
    }
    let Some(status) = &shown.status else {
        return card.child(muted_row(if shown.checking {
            "Checking\u{2026}"
        } else {
            "Bruk hasn't heard from the module yet."
        }));
    };
    match status {
        InstallStatus::NotInstalled { download_preview } => {
            let card = card.child(value_row("Status", "Not installed".to_owned(), false));
            match download_preview {
                Some(preview) => with_version_choice(
                    card.child(card_divider())
                        .child(download_consent(provider, preview, name)),
                ),
                None => card.child(card_divider()).child(muted_row(&format!(
                    "Bruk can\u{2019}t install {name} itself. Install it, then check again."
                ))),
            }
        }
        InstallStatus::Installing {
            target_version,
            progress,
        } => {
            let activity = InstallActivity {
                checking: false,
                progress: progress.clone(),
                stopping: false,
            };
            card.child(install_progress(
                provider,
                &activity,
                target_version.as_deref(),
            ))
        }
        InstallStatus::Installed {
            version,
            available_update,
            pinned_version,
            rollback_version,
            detail,
        } => {
            let pinned = pinned_version.as_deref() == Some(version.as_str());
            let shown = if pinned {
                format!("{version} (kept at this version)")
            } else {
                version.clone()
            };
            let mut card = card.child(value_row("Version", shown, true));
            if let Some(detail) = detail {
                card = card
                    .child(card_divider())
                    .child(value_row("Source", detail.clone(), false));
            }
            with_version_choice(card.child(card_divider()).child(installed_actions(
                provider,
                capabilities,
                name,
                version,
                available_update.as_deref(),
                pinned_version.as_deref(),
                rollback_version.as_deref(),
            )))
        }
        InstallStatus::Error {
            message,
            retryable,
            installed_version,
        } => {
            let mut card = card.child(
                view().px(px(16.0)).py(px(11.0)).gap(px(4.0)).child(
                    text(message.clone())
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::destructive_text()),
                ),
            );
            if let Some(version) = installed_version {
                card = card.child(card_divider()).child(value_row(
                    "Version",
                    format!("{version} (still works)"),
                    true,
                ));
            }
            if *retryable {
                card = card.child(card_divider()).child(
                    button_row().child(
                        primary_button("Try Again".to_owned(), {
                            let provider = provider.clone();
                            move || {
                                store::install_agent_module(
                                    &provider,
                                    InstallRequest::InstallOrUpdate,
                                )
                            }
                        })
                        .test_id(&id(provider, "install-retry")),
                    ),
                );
            }
            with_version_choice(card)
        }
        _ => card.child(muted_row("Bruk doesn\u{2019}t know this install state.")),
    }
}

fn download_consent(provider: &AccountRef, preview: &DownloadPreview, name: &str) -> AnyElement {
    let mut details = view()
        .test_id(&id(provider, "download-preview"))
        .gap(px(0.0))
        .child(
            view().px(px(16.0)).pt(px(11.0)).pb(px(4.0)).child(
                text(format!(
                    "To run {name}, Bruk downloads {} {} and checks it before installing it.",
                    preview.package_name, preview.version
                ))
                .text_size(px(12.5))
                .text_color(palette::text_secondary()),
            ),
        )
        .child(value_row("From", preview.source_url.clone(), true));
    if let Some(bytes) = preview.estimated_size_bytes {
        details = details.child(value_row(
            "Size",
            format!("About {}", format_size(bytes)),
            false,
        ));
    }
    if preview.license_name.is_some() || preview.license_url.is_some() {
        let license = preview
            .license_name
            .clone()
            .unwrap_or_else(|| "License".to_owned());
        let row = match preview.license_url.clone() {
            // A long name is cut with an ellipsis inside the row.
            Some(url) => view()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .px(px(16.0))
                .py(px(11.0))
                .child(factory_ui_common::settings_form::row_label("License"))
                .child(
                    agent_link(url)
                        .test_id(&id(provider, "license"))
                        .accessibility_label(license.clone())
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .child(
                            text(license)
                                .shrink_and_truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::link_blue()),
                        ),
                ),
            None => value_row("License", license, false),
        };
        details = details.child(row);
    }
    details
        .child(
            button_row().child(
                primary_button("Download and Install".to_owned(), {
                    let provider = provider.clone();
                    move || store::install_agent_module(&provider, InstallRequest::InstallOrUpdate)
                })
                .test_id(&id(provider, "install-button")),
            ),
        )
        .into_element()
}

/// A box to type a version in, to install it and keep the agent there.
fn version_choice(provider: &AccountRef, name: &str, ui: AgentModulePageUi) -> View {
    let versions = ui.versions;
    let agent = provider.provider().as_str().to_owned();
    let typed = move || {
        versions
            .with(|versions| versions.get(&agent).cloned())
            .unwrap_or_default()
    };
    let install = {
        let provider = provider.clone();
        move || {
            let version = versions
                .with_untracked(|versions| versions.get(provider.provider().as_str()).cloned())
                .unwrap_or_default();
            if version.trim().is_empty() {
                return;
            }
            versions.update(|versions| {
                versions.remove(provider.provider().as_str());
            });
            store::install_agent_module(&provider, InstallRequest::InstallVersion { version });
        }
    };
    let press = install.clone();
    let blank = {
        let typed = typed.clone();
        move || typed().trim().is_empty()
    };
    let changed = provider.provider().as_str().to_owned();
    view()
        .px(px(16.0))
        .py(px(11.0))
        .gap(px(8.0))
        .child(
            text(format!(
                "To use another version, enter its number. Bruk keeps {name} there until you let it update."
            ))
            .text_size(px(12.5))
            .text_color(palette::text_secondary()),
        )
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    input(format!("{name} version to install"))
                        .test_id(&id(provider, "version"))
                        .value(typed)
                        .on_change(move |text: &str| {
                            versions.update(|versions| {
                                versions.insert(changed.clone(), text.to_owned());
                            })
                        })
                        .on_submit(move |_: &str| install())
                        .placeholder("Version")
                        .w(px(140.0))
                        .px(px(9.0))
                        .py(px(6.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::card_inset_bg())
                        .rounded(px(7.0))
                        .text_color(palette::text_primary()),
                )
                .child(
                    secondary_button("Install This Version".to_owned(), press)
                        .test_id(&id(provider, "install-version"))
                        .disabled(blank),
                ),
        )
}

fn install_progress(
    provider: &AccountRef,
    activity: &InstallActivity,
    target_version: Option<&str>,
) -> AnyElement {
    let phase = activity
        .progress
        .as_ref()
        .map(|progress| progress.phase.clone())
        .unwrap_or_else(|| match (activity.checking, target_version) {
            (true, _) => "Checking for updates\u{2026}".to_owned(),
            (false, Some(version)) => format!("Installing {version}\u{2026}"),
            (false, None) => "Installing\u{2026}".to_owned(),
        });
    let fraction = activity
        .progress
        .as_ref()
        .and_then(ProgressReport::fraction);
    let amount = activity.progress.as_ref().and_then(progress_amount);
    let mut block = view()
        .test_id(&id(provider, "install-progress"))
        .px(px(16.0))
        .py(px(12.0))
        .gap(px(8.0))
        // A long phase wraps beside Cancel, which stays whole, so the install can always be
        // cancelled.
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    text(phase.clone())
                        .test_id(&id(provider, "install-phase"))
                        .shrink_and_wrap()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                )
                .child(
                    secondary_button(
                        if activity.stopping {
                            "Stopping\u{2026}".to_owned()
                        } else {
                            "Cancel".to_owned()
                        },
                        {
                            let provider = provider.clone();
                            move || store::cancel_agent_module_install(&provider)
                        },
                    )
                    .test_id(&id(provider, "install-cancel"))
                    .flex_shrink_0()
                    .disabled(activity.stopping),
                ),
        );
    let label = match &amount {
        Some(amount) => format!("{phase}, {amount}"),
        None => phase,
    };
    block = block.child(factory_ui_common::controls::activity_progress(
        label,
        fraction,
        palette::segmented_track_bg(),
        palette::nav_active_bg(),
    ));
    if let Some(amount) = amount {
        block = block.child(
            text(amount)
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    }
    block.into_element()
}

fn progress_amount(progress: &ProgressReport) -> Option<String> {
    let percent = progress
        .fraction()
        .map(|fraction| format!(" ({:.0}%)", fraction * 100.0))
        .unwrap_or_default();
    match (progress.unit, progress.total) {
        (ProgressUnit::Bytes, Some(total)) => Some(format!(
            "{} of {}{percent}",
            format_size(progress.completed),
            format_size(total)
        )),
        (ProgressUnit::Bytes, None) if progress.completed > 0 => {
            Some(format_size(progress.completed))
        }
        (ProgressUnit::Steps, Some(total)) => {
            Some(format!("Step {} of {total}", progress.completed.min(total)))
        }
        _ => None,
    }
}

/// Bytes for people: `202 MB`, `1.4 GB`.
fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let bytes = bytes as f64;
    if bytes < KB {
        return format!("{bytes:.0} bytes");
    }
    let (value, unit) = if bytes < KB * KB {
        (bytes / KB, "KB")
    } else if bytes < KB * KB * KB {
        (bytes / (KB * KB), "MB")
    } else {
        (bytes / (KB * KB * KB), "GB")
    };
    if value < 10.0 {
        format!("{value:.1} {unit}")
    } else {
        format!("{value:.0} {unit}")
    }
}

fn installed_actions(
    provider: &AccountRef,
    capabilities: &AgentCapabilities,
    name: &str,
    version: &str,
    available_update: Option<&str>,
    pinned_version: Option<&str>,
    rollback_version: Option<&str>,
) -> AnyElement {
    let mut column = view().px(px(16.0)).py(px(11.0)).gap(px(8.0));
    let pinned = pinned_version.is_some();
    match (available_update, pinned) {
        (Some(update), false) => {
            column = column.child(
                text(format!("{name} {update} is available."))
                    .text_size(px(12.5))
                    .text_color(palette::text_secondary()),
            );
        }
        (Some(update), true) => {
            column = column.child(
                text(format!(
                    "{name} {update} is available, but Bruk keeps {name} at {}. Let it update to install it.",
                    pinned_version.unwrap_or(version)
                ))
                .text_size(px(12.5))
                .text_color(palette::text_secondary()),
            );
        }
        _ => {}
    }
    let mut buttons = view().flex_row().flex_wrap().items_center().gap(px(8.0));
    if let (Some(update), false) = (available_update, pinned) {
        buttons = buttons.child(
            primary_button(format!("Update to {update}"), {
                let provider = provider.clone();
                move || store::install_agent_module(&provider, InstallRequest::InstallOrUpdate)
            })
            .test_id(&id(provider, "update")),
        );
    } else {
        buttons = buttons.child(
            secondary_button("Check for Updates".to_owned(), {
                let provider = provider.clone();
                move || store::install_agent_module(&provider, InstallRequest::CheckForUpdate)
            })
            .test_id(&id(provider, "check-updates")),
        );
    }
    if capabilities.supports_version_pinning {
        buttons = buttons.child(if pinned {
            secondary_button("Let It Update".to_owned(), {
                let provider = provider.clone();
                move || store::pin_agent_module_version(&provider, None)
            })
            .test_id(&id(provider, "unpin"))
        } else {
            let version = version.to_owned();
            secondary_button("Keep This Version".to_owned(), {
                let provider = provider.clone();
                move || store::pin_agent_module_version(&provider, Some(version.clone()))
            })
            .test_id(&id(provider, "pin"))
        });
    }
    if capabilities.supports_rollback
        && let Some(previous) = rollback_version
    {
        let previous = previous.to_owned();
        let name = name.to_owned();
        buttons = buttons.child(
            secondary_button(format!("Go Back to {previous}…"), {
                let provider = provider.clone();
                move || {
                    let provider = provider.clone();
                    confirm_destructive(
                        format!("Go back to {name} {previous}?"),
                        format!("Bruk keeps {name} there until you let it update."),
                        format!("Go Back to {previous}"),
                        move || store::rollback_agent_module_version(&provider),
                    );
                }
            })
            .test_id(&id(provider, "rollback")),
        );
    }
    column.child(buttons).into_element()
}

// --- Account -------------------------------------------------------------------------------

/// What the Account card shows.
#[derive(Debug, Clone, PartialEq)]
struct AccountShown {
    /// The sign-in running, but for its time left, which a line of its own follows
    /// ([`sign_in_time_left`]), so the countdown doesn't draw the card again every second.
    sign_in: Option<SignInActivity>,
    /// What the last check found.
    auth: Option<AuthStatus>,
    ownership: LoginOwnership,
    restricted_methods: Vec<String>,
    /// The last check found a version installed that runs.
    installed: bool,
    /// No check has answered yet, and one is running.
    checking: bool,
    signing_out: bool,
    capabilities: AgentCapabilities,
    name: String,
}

impl AccountShown {
    fn of(page: &AgentModulePage, provider: &AccountRef) -> Self {
        let mut restricted_methods = Vec::new();
        if let Some(descriptor) = &page.descriptor
            && descriptor.supports_accounts()
            && store::preferences().agent_accounts().into_iter().any(|a| {
                &a.provider == provider.provider()
                    && a.id != provider.id()
                    && matches!(
                        a.login_ownership,
                        LoginOwnership::Linked | LoginOwnership::Shared
                    )
            })
        {
            restricted_methods = descriptor
                .account_methods
                .iter()
                .filter(|m| !m.independent)
                .map(|m| m.id.clone())
                .collect();
        }
        Self {
            restricted_methods,
            sign_in: page.sign_in.clone().map(|mut activity| {
                activity.seconds_left = 0;
                activity
            }),
            auth: page.status.as_ref().map(|status| status.auth.clone()),
            ownership: page
                .status
                .as_ref()
                .zip(page.descriptor.as_ref())
                .map(|(s, d)| d.login_ownership(&s.auth))
                .unwrap_or_default(),
            installed: page
                .status
                .as_ref()
                .is_some_and(|status| status.install.usable_version().is_some()),
            checking: page.status.is_none() && page.checking_status,
            signing_out: page.signing_out,
            capabilities: capabilities(page),
            name: page.name(provider.provider()),
        }
    }
}

fn sign_in_label(method: Option<&str>) -> &str {
    match method {
        Some("claude-ai-login") => "Claude subscription",
        Some("console-login") => "Anthropic Console",
        Some("bruk-claude-api-key") => "Anthropic API key",
        Some("bruk-claude-bedrock") => "Amazon Bedrock",
        Some("bruk-claude-vertex") => "Google Vertex AI",
        Some("chat-gpt") => "ChatGPT",
        Some("chat-gpt-device-code") => "ChatGPT device code",
        Some("api-key") => "API key",
        Some("bruk-codex-user-login") => "Codex CLI",
        Some(id) => id,
        None => "Provider login",
    }
}

fn account_card(provider: &AccountRef, shown: &AccountShown, ui: AgentModulePageUi) -> View {
    let (capabilities, name) = (&shown.capabilities, shown.name.as_str());
    let card = card("Account")
        .test_id(&id(provider, "account"))
        .child(card_divider());
    if let Some(activity) = &shown.sign_in {
        return card.child(sign_in_progress(provider, activity));
    }
    let Some(auth) = &shown.auth else {
        return card.child(muted_row(if shown.checking {
            "Checking\u{2026}"
        } else {
            "Bruk hasn't heard from the module yet."
        }));
    };
    match auth {
        AuthStatus::SignedIn {
            account_label,
            plan,
            method_id,
            ..
        } => signed_in(
            provider,
            card.child(value_row(
                "Sign-in method",
                sign_in_label(method_id.as_deref()).to_owned(),
                false,
            ))
            .child(muted_row(match shown.ownership {
                LoginOwnership::Managed => {
                    "Bruk manages this login. It can start work automatically."
                }
                LoginOwnership::Linked => "Linked login. Only manual runs and chats can use it.",
                LoginOwnership::Shared => "Shared login. Only manual runs and chats can use it.",
                LoginOwnership::Unknown => {
                    "Bruk cannot verify who manages this login. Start work manually."
                }
            }))
            .child(card_divider()),
            capabilities,
            name,
            account_label.as_deref(),
            plan.as_deref(),
            shown.ownership,
            method_id.as_deref(),
            shown.signing_out,
        ),
        AuthStatus::SignedOut { methods, reason } => {
            let mut card = card.child(value_row("Account", "Not signed in".to_owned(), false));
            // What the login lacks, when the module says (a cloud sign-in missing a setting).
            if let Some(reason) = reason {
                card = card.child(muted_row(reason));
                if methods.is_empty() {
                    // An unavailable linked login can still be disconnected.
                    if shown.installed && capabilities.supports_sign_out {
                        let warning = if capabilities.machine_wide_login {
                            format!(
                                "Other apps on this Mac that run the same {name} server share its login, so signing out here signs them out too."
                            )
                        } else {
                            format!(
                                "Disconnect this {name} login from Bruk? You can then sign in again."
                            )
                        };
                        card = card.child(card_divider()).child(sign_out_control(
                            provider,
                            warning,
                            shown.signing_out,
                        ));
                    }
                    return card;
                }
            }
            sign_in_methods(provider, card, shown, methods, name, ui)
        }
        AuthStatus::Unknown { reason, methods } => {
            let mut card = card.child(muted_row(reason));
            // It may still be signed in (Antigravity can't say), so signing out stays on offer
            // beside signing in, saying who else it signs out.
            if capabilities.supports_sign_out && shown.installed {
                let warning = if capabilities.machine_wide_login {
                    format!(
                        "Other apps on this Mac that run the same {name} server share its login, so signing out here signs them out too."
                    )
                } else {
                    format!("Bruk\u{2019}s {name} will need to sign in again before it can run.")
                };
                card = card.child(card_divider()).child(sign_out_control(
                    provider,
                    warning,
                    shown.signing_out,
                ));
            }
            if methods.is_empty() {
                return card;
            }
            sign_in_methods(provider, card, shown, methods, name, ui)
        }
        _ => card.child(muted_row("Bruk doesn\u{2019}t know this sign-in state.")),
    }
}

#[allow(clippy::too_many_arguments)]
fn signed_in(
    provider: &AccountRef,
    mut card: View,
    capabilities: &AgentCapabilities,
    name: &str,
    account: Option<&str>,
    plan: Option<&str>,
    ownership: LoginOwnership,
    method: Option<&str>,
    signing_out: bool,
) -> View {
    card = card.child(value_row(
        "Account",
        account.unwrap_or("Signed in").to_owned(),
        false,
    ));
    if let Some(plan) = plan.filter(|plan| !plan.trim().is_empty()) {
        card = card
            .child(card_divider())
            .child(value_row("Plan", plan.to_owned(), false));
    }
    let linked_login = ownership == LoginOwnership::Linked;
    let shared_machine_wide = ownership == LoginOwnership::Shared;
    let cloud = matches!(method, Some("bruk-claude-bedrock" | "bruk-claude-vertex"));
    let scope = if linked_login {
        "Linked CLI login"
    } else if shared_machine_wide {
        "Shared across apps"
    } else {
        "This profile"
    };
    card = card
        .child(card_divider())
        .child(value_row("Sign-in scope", scope.to_owned(), false));
    let note = if linked_login {
        Some(format!(
            "Bruk uses your own {name} login, linked into its folder rather than copied."
        ))
    } else if cloud {
        Some(format!(
            "{} uses the cloud credentials available on this Mac.",
            sign_in_label(method)
        ))
    } else if shared_machine_wide {
        Some(format!(
            "Other apps on this Mac that run the same {name} server share this login."
        ))
    } else {
        None
    };
    if let Some(note) = note {
        card = card.child(card_divider()).child(muted_row(&note));
    }
    if !capabilities.supports_sign_out {
        return card;
    }
    let warning = if linked_login {
        format!(
            "Signing out only unlinks your {name} login from Bruk. You stay signed in to {name} itself."
        )
    } else if cloud {
        "Signing out disconnects this account from Bruk. Your AWS and Google Cloud credentials stay signed in.".to_owned()
    } else if shared_machine_wide {
        format!(
            "Other apps on this Mac that run the same {name} server share this login, so signing out here signs them out too."
        )
    } else {
        format!("Bruk\u{2019}s {name} will need to sign in again before it can run.")
    };
    card.child(card_divider())
        .child(sign_out_control(provider, warning, signing_out))
}

/// The Sign Out button explains the login scope before proceeding.
fn sign_out_control(provider: &AccountRef, warning: String, signing_out: bool) -> View {
    view().px(px(16.0)).py(px(11.0)).gap(px(8.0)).child(
        view().flex_row().child(
            secondary_button(
                if signing_out {
                    "Signing Out\u{2026}".to_owned()
                } else {
                    "Sign Out\u{2026}".to_owned()
                },
                {
                    let provider = provider.clone();
                    move || {
                        let provider = provider.clone();
                        confirm_destructive(
                            format!("Sign out of {}?", store::agent_label(provider.provider())),
                            warning.clone(),
                            "Sign Out",
                            move || store::sign_out_agent_module(&provider),
                        );
                    }
                },
            )
            .test_id(&id(provider, "sign-out"))
            .disabled(signing_out),
        ),
    )
}

fn sign_in_methods(
    provider: &AccountRef,
    mut card: View,
    shown: &AccountShown,
    methods: &[AuthMethod],
    name: &str,
    ui: AgentModulePageUi,
) -> View {
    if !shown.installed {
        return card
            .child(card_divider())
            .child(muted_row(&format!("Install {name} to sign in.")));
    }
    if methods.is_empty() {
        return card.child(card_divider()).child(muted_row(&format!(
            "{name} offers no way to sign in from Bruk."
        )));
    }
    if methods
        .iter()
        .any(|m| shown.restricted_methods.contains(&m.id))
    {
        card = card.child(muted_row(
            "Another account uses a linked or shared login. Use an independent login here.",
        ));
    }
    for method in methods
        .iter()
        .filter(|m| !shown.restricted_methods.contains(&m.id))
    {
        card = card
            .child(card_divider())
            .child(sign_in_method(provider, method, ui));
    }
    card
}

fn sign_in_method(provider: &AccountRef, method: &AuthMethod, ui: AgentModulePageUi) -> AnyElement {
    let hint = match method.kind {
        AuthMethodKind::BrowserOAuth | AuthMethodKind::EnterpriseOAuth => {
            Some("Opens your browser to sign in.")
        }
        AuthMethodKind::DeviceCode => Some("Shows a code to enter on another page."),
        AuthMethodKind::ApiKey => {
            Some("Paste a key; Bruk passes it to the agent and doesn\u{2019}t keep it.")
        }
        _ => None,
    };
    let description = match (&method.description, hint) {
        (Some(description), _) => Some(description.clone()),
        (None, hint) => hint.map(str::to_owned),
    };
    let mut left = view().flex_1().min_w(px(0.0)).gap(px(2.0)).child(
        text(method.label.clone())
            .text_size(px(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_primary()),
    );
    if let Some(description) = description {
        left = left.child(
            text(description)
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    }
    let method_id = method.id.clone();
    let sign_in_id = id(provider, &format!("sign-in-{}", method.id));
    let control: AnyElement = if method.kind == AuthMethodKind::ApiKey {
        let keys = ui.api_keys;
        let key = format!("{}:{}", provider.id(), method.id);
        let change_key = key.clone();
        let submit_key = key.clone();
        let submit_method = method_id.clone();
        let submit = {
            let provider = provider.clone();
            move || {
                let typed = keys.with_untracked(|keys| keys.get(&submit_key).cloned());
                keys.update(|keys| {
                    keys.remove(&submit_key);
                });
                store::sign_in_agent_module(
                    &provider,
                    &submit_method,
                    Some(typed.unwrap_or_default()),
                );
            }
        };
        let press = submit.clone();
        view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                input(format!("API key for {}", method.label))
                    .test_id(&id(provider, &format!("api-key-{}", method.id)))
                    .masked(true)
                    .value(move || {
                        keys.with(|keys| keys.get(&key).cloned())
                            .unwrap_or_default()
                    })
                    .on_change(move |text: &str| {
                        keys.update(|keys| {
                            keys.insert(change_key.clone(), text.to_owned());
                        })
                    })
                    .on_submit(move |_: &str| submit())
                    .placeholder("Key")
                    .w(px(200.0))
                    .px(px(9.0))
                    .py(px(6.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::card_inset_bg())
                    .rounded(px(7.0))
                    .text_color(palette::text_primary()),
            )
            .child(primary_button("Sign In".to_owned(), press).test_id(&sign_in_id))
            .into_element()
    } else {
        primary_button("Sign In".to_owned(), {
            let provider = provider.clone();
            move || store::sign_in_agent_module(&provider, &method_id, None)
        })
        .test_id(&sign_in_id)
        .accessibility_label(format!("Sign in: {}", method.label))
        .into_element()
    };
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .px(px(16.0))
        .py(px(12.0))
        .child(left)
        .child(control)
        .into_element()
}

// The store validates each destination before handing it to the browser.
fn agent_link(url: String) -> nsh_base::LinkElement {
    let valid = store::is_openable_sign_in_url(&url);
    nsh_base::link()
        .disabled(!valid)
        .focus_visible(factory_ui_common::controls::focus_ring)
        .open_with(nsh_base::LinkOpenWith::App)
        .href(valid.then(|| SharedString::from(url)))
        .on_open(|url: &SharedString| store::open_agent_module_sign_in_url(url))
}

fn sign_in_link(label: &'static str, url: String) -> nsh_base::LinkElement {
    agent_link(url)
        .accessibility_label(label)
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
                .text_color(palette::link_blue()),
        )
}

fn sign_in_progress(provider: &AccountRef, activity: &SignInActivity) -> AnyElement {
    let mut block = view()
        .test_id(&id(provider, "sign-in-progress"))
        .px(px(16.0))
        .py(px(12.0))
        .gap(px(10.0))
        .child(
            text(format!("Signing in with {}\u{2026}", activity.method_label))
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        );
    if let Some(message) = &activity.message {
        block = block.child(
            text(message.clone())
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        );
    }
    if let Some((code, verification_url)) = &activity.device_code {
        let copy_code = code.clone();
        let open_url = verification_url.clone();
        block = block
            .child(
                text(format!("Enter this code at {verification_url}:"))
                    .text_size(px(12.5))
                    .text_color(palette::text_secondary()),
            )
            .child(
                text(code.clone())
                    .test_id(&id(provider, "device-code"))
                    .app_class("font-mono")
                    .text_size(px(22.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
            )
            .child(
                view()
                    .flex_row()
                    .gap(px(8.0))
                    .child(
                        secondary_button("Copy Code".to_owned(), move || {
                            drop(nsh_core::element::set_clipboard_text(copy_code.clone()));
                        })
                        .test_id(&id(provider, "device-code-copy")),
                    )
                    .child(
                        sign_in_link("Open Page", open_url)
                            .test_id(&id(provider, "device-code-open")),
                    ),
            );
    }
    if let Some((url, opened)) = &activity.url {
        let open_url = url.clone();
        let copy_url = url.clone();
        block = block
            .child(
                text(if *opened {
                    "Your browser opened the sign-in page. If it didn\u{2019}t, open it again or copy the link:"
                } else {
                    "Open this page to sign in:"
                })
                .text_size(px(12.5))
                .text_color(palette::text_secondary()),
            )
            // A sign-in link's query has no place to break: it keeps to one line, cut with an
            // ellipsis, and Copy Link copies all of it.
            .child(
                text(url.clone())
                    .test_id(&id(provider, "sign-in-url"))
                    .shrink_and_truncate()
                    .app_class("font-mono")
                    .text_size(px(12.0))
                    .text_color(palette::text_primary()),
            )
            .child(
                view()
                    .flex_row()
                    .gap(px(8.0))
                    .child(
                        sign_in_link(if *opened { "Open Again" } else { "Open Page" }, open_url)
                        .test_id(&id(provider, "sign-in-open")),
                    )
                    .child(
                        secondary_button("Copy Link".to_owned(), move || {
                            drop(nsh_core::element::set_clipboard_text(copy_url.clone()));
                        })
                        .test_id(&id(provider, "sign-in-copy")),
                    ),
            );
    }
    block
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    text({
                        let provider = provider.clone();
                        move || sign_in_time_left(&store::agent_module_page(&provider))
                    })
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
                )
                .child(
                    secondary_button("Cancel".to_owned(), {
                        let provider = provider.clone();
                        move || store::cancel_agent_module_sign_in(&provider)
                    })
                    .test_id(&id(provider, "sign-in-cancel"))
                    .disabled(activity.stopping),
                ),
        )
        .into_element()
}

/// How long Bruk waits yet for the sign-in running on `page`, or that it's stopping.
fn sign_in_time_left(page: &AgentModulePage) -> String {
    let Some(activity) = &page.sign_in else {
        return String::new();
    };
    if activity.stopping {
        return "Stopping\u{2026}".to_owned();
    }
    let minutes = activity.seconds_left / 60;
    if minutes > 0 {
        format!("Bruk stops waiting in {minutes} min.")
    } else {
        format!("Bruk stops waiting in {} s.", activity.seconds_left)
    }
}

// --- Pieces --------------------------------------------------------------------------------

fn muted_row(message: &str) -> View {
    view().px(px(16.0)).py(px(11.0)).child(
        text(message.to_owned())
            .text_size(px(12.5))
            .text_color(palette::text_muted()),
    )
}

fn button_row() -> View {
    view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(11.0))
}
