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

use factory_module_api::{
    ProgressReport, ProgressUnit,
    agent::{
        AgentCapabilities, AgentStatus, AuthMethod, AuthMethodKind, AuthStatus, DownloadPreview,
        InstallRequest, InstallStatus,
    },
};
use factory_store::{self as store, AgentModulePage, InstallActivity, SignInActivity};
use factory_types::AgentProviderId;
use factory_ui_common::settings_form::{
    SettingsForm, SettingsFormState, card, card_divider, notice_banner, primary_button,
    secondary_button, value_row,
};
use factory_ui_kit::palette;
use nsh_base::{button, input};
use nsh_core::prelude::*;

/// What the page keeps between redraws: text being typed and confirmations waiting. Create it
/// once, outside anything drawn again.
#[derive(Clone, Copy)]
pub struct AgentModulePageUi {
    form: SettingsFormState,
    api_keys: Signal<BTreeMap<String, String>>,
    confirming: Signal<Option<Confirm>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Confirm {
    SignOut(AgentProviderId),
    Rollback(AgentProviderId),
}

impl AgentModulePageUi {
    pub fn new() -> Self {
        Self {
            form: SettingsFormState::new(),
            api_keys: signal(BTreeMap::new()),
            confirming: signal(None),
        }
    }
}

impl Default for AgentModulePageUi {
    fn default() -> Self {
        Self::new()
    }
}

fn id(provider: &AgentProviderId, rest: &str) -> String {
    format!("prefs-{}-module-{rest}", provider.as_str())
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
pub fn agent_module_page(provider: AgentProviderId, ui: AgentModulePageUi) -> impl IntoElement {
    store::ensure_agent_module_page(&provider);
    dynamic(move || {
        let page = store::agent_module_page(&provider);
        page_body(&provider, &page, ui)
    })
}

fn page_body(
    provider: &AgentProviderId,
    page: &AgentModulePage,
    ui: AgentModulePageUi,
) -> AnyElement {
    let name = page.name(provider);
    if let Some(reason) = &page.unavailable {
        let mut body = card("Agent module")
            .test_id(&id(provider, "unavailable"))
            .child(card_divider())
            .child(
                view().px(px(16.0)).py(px(12.0)).child(
                    text(reason.clone())
                        .text_size(px(12.5))
                        .text_color(palette::text_secondary()),
                ),
            );
        if !page.loading {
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
        return body.into_element();
    }
    if page.descriptor.is_none() {
        return text(format!("Loading {name}\u{2019}s settings\u{2026}"))
            .test_id(&id(provider, "loading"))
            .text_size(px(12.5))
            .text_color(palette::text_muted())
            .into_element();
    }
    let capabilities = page
        .descriptor
        .as_ref()
        .map(|descriptor| descriptor.capabilities.clone())
        .unwrap_or_default();

    let mut column = view().gap(px(14.0));
    if let Some(status) = &page.status {
        for warning in &status.warnings {
            column = column.child(notice_banner(
                warning,
                &id(provider, &format!("warning-{}", warning.id)),
            ));
        }
    }
    column = column
        .child(install_card(provider, page, &capabilities, &name, ui))
        .child(account_card(provider, page, &capabilities, &name, ui));

    if let Some(schema) = page.schema.clone().filter(|schema| !schema.is_empty()) {
        column = column.child(
            SettingsForm::new(
                format!("prefs-{}-setting", provider.as_str()),
                schema,
                page.values.clone(),
                ui.form,
            )
            .problems(page.problems.clone())
            .hints(page.hints(provider))
            .action_running(page.action_running.clone())
            .secret_choices(store::pickable_secrets())
            .on_manage_secrets(|| {
                store::open_preferences_tab(factory_config::PreferencesTab::Secrets)
            })
            .on_change({
                let provider = provider.clone();
                move |field, value| store::set_agent_module_setting(&provider, field, value)
            })
            .on_action({
                let provider = provider.clone();
                move |action| store::run_agent_module_action(&provider, action)
            })
            .render(),
        );
    }

    if let Some(descriptor) = &page.descriptor
        && !descriptor.caveats.is_empty()
    {
        let mut caveats = card("Good to know").test_id(&id(provider, "caveats"));
        for caveat in &descriptor.caveats {
            caveats = caveats
                .child(card_divider())
                .child(view().px(px(12.0)).py(px(10.0)).child(notice_banner(
                    caveat,
                    &id(provider, &format!("caveat-{}", caveat.id)),
                )));
        }
        column = column.child(caveats);
    }

    if let Some(error) = &page.error {
        column = column.child(
            text(error.clone())
                .test_id(&id(provider, "error"))
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::destructive_text()),
        );
    }
    if let Some(feedback) = &page.feedback {
        column = column.child(
            text(feedback.clone())
                .test_id(&id(provider, "feedback"))
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    }
    column.into_element()
}

// --- Installation --------------------------------------------------------------------------

fn install_card(
    provider: &AgentProviderId,
    page: &AgentModulePage,
    capabilities: &AgentCapabilities,
    name: &str,
    ui: AgentModulePageUi,
) -> View {
    let card = card("Installation")
        .test_id(&id(provider, "install"))
        .child(card_divider());
    if let Some(activity) = &page.install {
        return card.child(install_progress(provider, activity, None));
    }
    let Some(status) = &page.status else {
        return card.child(muted_row(if page.checking_status {
            "Checking\u{2026}"
        } else {
            "Bruk hasn't heard from the module yet."
        }));
    };
    match &status.install {
        InstallStatus::NotInstalled { download_preview } => {
            let card = card.child(value_row("Status", "Not installed".to_owned(), false));
            match download_preview {
                Some(preview) => card
                    .child(card_divider())
                    .child(download_consent(provider, preview, name)),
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
            card.child(card_divider()).child(installed_actions(
                provider,
                capabilities,
                name,
                version,
                available_update.as_deref(),
                pinned_version.as_deref(),
                rollback_version.as_deref(),
                ui,
            ))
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
            card
        }
        _ => card.child(muted_row("Bruk doesn\u{2019}t know this install state.")),
    }
}

fn download_consent(
    provider: &AgentProviderId,
    preview: &DownloadPreview,
    name: &str,
) -> AnyElement {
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
            Some(url) => view()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .px(px(16.0))
                .py(px(11.0))
                .child(factory_ui_common::settings_form::row_label("License"))
                .child(
                    button()
                        .test_id(&id(provider, "license"))
                        .accessibility_label(license.clone())
                        .on_press(move || store::open_agent_module_sign_in_url(&url))
                        .child(
                            text(license)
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

fn install_progress(
    provider: &AgentProviderId,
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
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    text(phase)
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
                    .disabled(activity.stopping),
                ),
        );
    if let Some(fraction) = fraction {
        block = block.child(
            view()
                .h(px(6.0))
                .w_full()
                .rounded_full()
                .bg(palette::segmented_track_bg())
                .overflow_hidden()
                .child(
                    view()
                        .h_full()
                        .w(relative(fraction as f32))
                        .rounded_full()
                        .bg(palette::nav_active_bg()),
                ),
        );
    }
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

#[allow(clippy::too_many_arguments)]
fn installed_actions(
    provider: &AgentProviderId,
    capabilities: &AgentCapabilities,
    name: &str,
    version: &str,
    available_update: Option<&str>,
    pinned_version: Option<&str>,
    rollback_version: Option<&str>,
    ui: AgentModulePageUi,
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
        let confirming = ui.confirming;
        buttons = buttons.child(
            secondary_button(format!("Go Back to {previous}\u{2026}"), {
                let provider = provider.clone();
                move || confirming.set(Some(Confirm::Rollback(provider.clone())))
            })
            .test_id(&id(provider, "rollback")),
        );
        let previous = previous.to_owned();
        let name = name.to_owned();
        column = column.child(buttons).child(when(
            {
                let provider = provider.clone();
                move || confirming.get() == Some(Confirm::Rollback(provider.clone()))
            },
            {
                let provider = provider.clone();
                move || {
                    confirm_banner(
                        format!("Go back to {name} {previous}? Bruk keeps {name} there until you let it update."),
                        format!("Go Back to {previous}"),
                        id(&provider, "rollback-confirm"),
                        confirming,
                        {
                            let provider = provider.clone();
                            move || store::rollback_agent_module_version(&provider)
                        },
                    )
                }
            },
        ));
        return column.into_element();
    }
    column.child(buttons).into_element()
}

// --- Account -------------------------------------------------------------------------------

fn account_card(
    provider: &AgentProviderId,
    page: &AgentModulePage,
    capabilities: &AgentCapabilities,
    name: &str,
    ui: AgentModulePageUi,
) -> View {
    let card = card("Account")
        .test_id(&id(provider, "account"))
        .child(card_divider());
    if let Some(activity) = &page.sign_in {
        return card.child(sign_in_progress(provider, activity));
    }
    let Some(status) = &page.status else {
        return card.child(muted_row(if page.checking_status {
            "Checking\u{2026}"
        } else {
            "Bruk hasn't heard from the module yet."
        }));
    };
    match &status.auth {
        AuthStatus::SignedIn {
            account_label,
            plan,
            shared_machine_wide,
            linked_login,
            ..
        } => signed_in(
            provider,
            card,
            capabilities,
            name,
            account_label.as_deref(),
            plan.as_deref(),
            *shared_machine_wide,
            *linked_login,
            page.signing_out,
            ui,
        ),
        AuthStatus::SignedOut { methods, reason } => {
            let mut card = card.child(value_row("Account", "Not signed in".to_owned(), false));
            // What the login lacks, when the module says (a cloud sign-in missing a setting).
            if let Some(reason) = reason {
                card = card.child(muted_row(reason));
            }
            sign_in_methods(provider, card, status, methods, name, ui)
        }
        AuthStatus::Unknown { reason, methods } => {
            let mut card = card.child(muted_row(reason));
            // It may still be signed in (Antigravity can't say), so signing out stays on offer
            // beside signing in, saying who else it signs out.
            if capabilities.supports_sign_out && status.install.usable_version().is_some() {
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
                    page.signing_out,
                    ui,
                ));
            }
            if methods.is_empty() {
                return card;
            }
            sign_in_methods(provider, card, status, methods, name, ui)
        }
        _ => card.child(muted_row("Bruk doesn\u{2019}t know this sign-in state.")),
    }
}

#[allow(clippy::too_many_arguments)]
fn signed_in(
    provider: &AgentProviderId,
    mut card: View,
    capabilities: &AgentCapabilities,
    name: &str,
    account: Option<&str>,
    plan: Option<&str>,
    shared_machine_wide: bool,
    linked_login: bool,
    signing_out: bool,
    ui: AgentModulePageUi,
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
    let note = if linked_login {
        Some(format!(
            "Bruk uses your own {name} login, linked into its folder rather than copied."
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
    } else if shared_machine_wide {
        format!(
            "Other apps on this Mac that run the same {name} server share this login, so signing out here signs them out too."
        )
    } else {
        format!("Bruk\u{2019}s {name} will need to sign in again before it can run.")
    };
    card.child(card_divider())
        .child(sign_out_control(provider, warning, signing_out, ui))
}

/// The Sign Out button, and the banner that asks first, saying `warning`.
fn sign_out_control(
    provider: &AgentProviderId,
    warning: String,
    signing_out: bool,
    ui: AgentModulePageUi,
) -> View {
    let confirming = ui.confirming;
    view()
        .px(px(16.0))
        .py(px(11.0))
        .gap(px(8.0))
        .child(
            view().flex_row().child(
                secondary_button(
                    if signing_out {
                        "Signing Out\u{2026}".to_owned()
                    } else {
                        "Sign Out\u{2026}".to_owned()
                    },
                    {
                        let provider = provider.clone();
                        move || confirming.set(Some(Confirm::SignOut(provider.clone())))
                    },
                )
                .test_id(&id(provider, "sign-out"))
                .disabled(signing_out),
            ),
        )
        .child(when(
            {
                let provider = provider.clone();
                move || confirming.get() == Some(Confirm::SignOut(provider.clone()))
            },
            {
                let provider = provider.clone();
                move || {
                    confirm_banner(
                        warning.clone(),
                        "Sign Out".to_owned(),
                        id(&provider, "sign-out-confirm"),
                        confirming,
                        {
                            let provider = provider.clone();
                            move || store::sign_out_agent_module(&provider)
                        },
                    )
                }
            },
        ))
}

fn sign_in_methods(
    provider: &AgentProviderId,
    mut card: View,
    status: &AgentStatus,
    methods: &[AuthMethod],
    name: &str,
    ui: AgentModulePageUi,
) -> View {
    if status.install.usable_version().is_none() {
        return card
            .child(card_divider())
            .child(muted_row(&format!("Install {name} to sign in.")));
    }
    if methods.is_empty() {
        return card.child(card_divider()).child(muted_row(&format!(
            "{name} offers no way to sign in from Bruk."
        )));
    }
    for method in methods {
        card = card
            .child(card_divider())
            .child(sign_in_method(provider, method, ui));
    }
    card
}

fn sign_in_method(
    provider: &AgentProviderId,
    method: &AuthMethod,
    ui: AgentModulePageUi,
) -> AnyElement {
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
        let key = method.id.clone();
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
                input()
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

fn sign_in_progress(provider: &AgentProviderId, activity: &SignInActivity) -> AnyElement {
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
                            nsh_core::element::set_clipboard(copy_code.clone())
                        })
                        .test_id(&id(provider, "device-code-copy")),
                    )
                    .child(
                        secondary_button("Open Page".to_owned(), move || {
                            store::open_agent_module_sign_in_url(&open_url)
                        })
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
            .child(
                text(url.clone())
                    .test_id(&id(provider, "sign-in-url"))
                    .app_class("font-mono")
                    .text_size(px(12.0))
                    .text_color(palette::text_primary()),
            )
            .child(
                view()
                    .flex_row()
                    .gap(px(8.0))
                    .child(
                        secondary_button(
                            if *opened { "Open Again" } else { "Open Page" }.to_owned(),
                            move || store::open_agent_module_sign_in_url(&open_url),
                        )
                        .test_id(&id(provider, "sign-in-open")),
                    )
                    .child(
                        secondary_button("Copy Link".to_owned(), move || {
                            nsh_core::element::set_clipboard(copy_url.clone())
                        })
                        .test_id(&id(provider, "sign-in-copy")),
                    ),
            );
    }
    let minutes = activity.seconds_left / 60;
    let left = if minutes > 0 {
        format!("Bruk stops waiting in {minutes} min.")
    } else {
        format!("Bruk stops waiting in {} s.", activity.seconds_left)
    };
    block
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    text(if activity.stopping {
                        "Stopping\u{2026}".to_owned()
                    } else {
                        left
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

fn confirm_banner(
    message: String,
    confirm_label: String,
    confirm_id: String,
    confirming: Signal<Option<Confirm>>,
    on_confirm: impl Fn() + 'static,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .p(px(12.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::destructive_text())
        .bg(palette::card_inset_bg())
        .child(
            view().flex_1().min_w(px(0.0)).child(
                text(message)
                    .text_size(px(12.5))
                    .text_color(palette::text_primary()),
            ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(secondary_button("Cancel".to_owned(), move || {
                    confirming.set(None)
                }))
                .child(
                    button()
                        .test_id(&confirm_id)
                        .on_press(move || {
                            confirming.set(None);
                            on_confirm();
                        })
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .bg(palette::destructive_text())
                        .active(|s| s.opacity(0.8))
                        .child(
                            text(confirm_label)
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                ),
        )
}
