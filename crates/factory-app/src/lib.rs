//! Software Factory macOS desktop UI built with Native Shell (`nsh`).

pub use factory_fonts as fonts;
pub use factory_logging::{boot_log, system_log};
pub(crate) use factory_store as store;
pub(crate) use factory_updater as updater;

mod commands;
#[cfg(target_os = "macos")]
mod contrast;
#[cfg(bruk_dev)]
pub mod self_host;
mod sessions;
#[cfg(target_os = "macos")]
mod sidebar_size;
pub mod startup;
pub use factory_types::Channel;
mod menu;
mod ui;
#[cfg(target_os = "macos")]
mod upgrade;

use std::{ffi::OsString, path::PathBuf};

pub use fonts::{
    EMBEDDED_FONTS, FONT_ASSETS, default_tokens, tokens_for_appearance, with_embedded_fonts,
};
use nsh_base::theme;
use nsh_core::{element::Root, prelude::*};

/// Starts boot instrumentation with the same version and schema for both binaries.
pub fn init_logging(entrypoint: &'static str) {
    boot_log::init_with_metadata(
        entrypoint,
        factory_types::BRUK_APP_VERSION,
        factory_types::BRUK_DATA_SCHEMA,
    );
}

/// Registers this crate's Native Shell UI set (`nsh.json` `"rust"`).
///
/// Native Shell calls this before startup. Handle offline help, artifact verification,
/// license notices, the SBOM, upgrades and the private relay here, as in the development executable.
#[native_module("software-factory/native")]
fn native(registry: &mut Registry) {
    startup::native();
    init_logging("nsh_native_module");
    let _span = boot_log::span("boot.native_module.register");
    registry.register::<App>().assets(fonts::FONT_ASSETS);
}

/// Root component mounted by `cargo run`, `nsh run`, and `nsh package`.
///
/// Opens the Bruk folder (`~/Bruk` by default) and loads tracked projects, or shows
/// first-launch setup when no folder has been chosen yet.
#[component]
pub fn App() -> impl IntoElement {
    init_logging("app_component");
    let mount_span = boot_log::span("boot.app.mount");
    if let Some(age_ms) = boot_log::process_age_ms() {
        boot_log::event("boot.app.mount.enter", &format!("proc_age_ms={age_ms:.1}"));
    }
    store::init_default(startup::take_launch(), factory_runner::LocalRunner);
    #[cfg(target_os = "macos")]
    {
        sidebar_size::watch();
        contrast::watch();
    }
    #[cfg(bruk_dev)]
    self_host::mounted();
    let surface = app_surface();
    boot_log::schedule_main_thread_ready(|cb| {
        drop(nsh_core::prelude::run_on_main_thread(cb));
    });
    let summary = format!(
        "needs_home_setup={} active_view={:?}",
        store::needs_home_setup(),
        store::active_view()
    );
    mount_span.finish(&summary);
    boot_log::finish_sync_boot(&summary);
    surface
}

/// Inject a locked, isolated profile into the same startup path as the desktop.
/// Each headless engine has its own root, so concurrent tests never share a pending launch.
pub fn root_with_launch(launch: factory_config::profile::Launch) -> Root {
    assert!(launch.is_isolated());
    let launch = std::sync::Mutex::new(Some(launch));
    Root::new::<App>(move || {
        startup::inject(launch.lock().unwrap().take().expect("one mount per launch"));
        Default::default()
    })
}

/// Builds a Native Shell [`Root`] backed by a specific SQLite database file.
///
/// Useful for isolated tests or custom storage locations.
pub fn root_with_db_path(db_path: PathBuf) -> Root {
    let db_path = db_path.to_string_lossy().into_owned();
    Root::new::<AppWithDb>(move || AppWithDbProps {
        db_path: db_path.clone(),
        open_menubar_popover: false,
        path_env_override: None,
    })
}

/// Builds a Native Shell [`Root`] backed by a specific SQLite database file and an explicit
/// `PATH` that helper CLIs (`gh`) are looked up on, for deterministic tests.
pub fn root_with_db_path_and_path_env(db_path: PathBuf, path_env: OsString) -> Root {
    let db_path = db_path.to_string_lossy().into_owned();
    let path_env_override = Some(path_env.to_string_lossy().into_owned());
    Root::new::<AppWithDb>(move || AppWithDbProps {
        db_path: db_path.clone(),
        open_menubar_popover: false,
        path_env_override: path_env_override.clone(),
    })
}

/// Builds a Native Shell [`Root`] backed by a specific SQLite database file
/// with the menu bar popover opened on launch (for headless UI tests).
pub fn root_with_db_path_and_menubar_popover(db_path: PathBuf) -> Root {
    let db_path = db_path.to_string_lossy().into_owned();
    Root::new::<AppWithDb>(move || AppWithDbProps {
        db_path: db_path.clone(),
        open_menubar_popover: true,
        path_env_override: Some(String::new()),
    })
}

/// Builds a Native Shell [`Root`] that resolves the Bruk folder from an explicit
/// [`factory_core::HomeEnvironment`] instead of this machine's, so first-launch setup can be
/// exercised in isolated tests. `path_env` is the `PATH` helper CLIs (`gh`) are looked up on.
pub fn root_with_home_environment(
    environment: factory_config::HomeEnvironment,
    path_env: OsString,
) -> Root {
    let props = AppWithHomeProps {
        env_override: environment.env_override.map(path_string),
        default_root: path_string(environment.default_root),
        locator_path: path_string(environment.locator_path),
        cache_dir: path_string(environment.cache_dir),
        path_env_override: path_env.to_string_lossy().into_owned(),
    };
    Root::new::<AppWithHome>(move || props.clone())
}

fn path_string(path: PathBuf) -> String {
    path.to_string_lossy().into_owned()
}

#[derive(Clone, PartialEq, Props)]
struct AppWithHomeProps {
    env_override: Option<String>,
    default_root: String,
    locator_path: String,
    cache_dir: String,
    path_env_override: String,
}

#[component]
fn AppWithHome(props: AppWithHomeProps) -> impl IntoElement {
    store::init_with_home_environment(
        factory_config::HomeEnvironment {
            env_override: props.env_override.as_ref().map(PathBuf::from),
            default_root: PathBuf::from(&props.default_root),
            locator_path: PathBuf::from(&props.locator_path),
            cache_dir: PathBuf::from(&props.cache_dir),
        },
        store::PathLookup::ExplicitPath(OsString::from(&props.path_env_override)),
        factory_runner::LocalRunner,
    );
    app_surface()
}

#[derive(Clone, PartialEq, Props)]
struct AppWithDbProps {
    db_path: String,
    open_menubar_popover: bool,
    path_env_override: Option<String>,
}

#[component]
fn AppWithDb(props: AppWithDbProps) -> impl IntoElement {
    match &props.path_env_override {
        Some(path_env) => store::init_with_database_path_and_path_lookup(
            std::path::Path::new(&props.db_path),
            store::PathLookup::ExplicitPath(OsString::from(path_env)),
            factory_runner::LocalRunner,
        ),
        None => store::init_with_database_path(
            std::path::Path::new(&props.db_path),
            factory_runner::LocalRunner,
        ),
    }
    if props.open_menubar_popover {
        store::open_menubar_popover(None);
    }
    app_surface()
}

/// Mount the full desktop with a store initialized by the host. This
/// lets the offline workflow harness interpose a publication barrier
/// while using Bruk's real windows, menus and lifecycle.
#[component]
pub fn AppWithStore() -> impl IntoElement {
    app_surface()
}

/// What every build of Bruk mounts: the menus, the menu bar item and what watches the app's work,
/// around the windows it declares. nsh renders this root into a host that never shows, and it
/// outlives the windows, so what has to last until Bruk has quit is registered here rather than in
/// the main window's content.
fn app_surface() -> impl IntoElement {
    // Native Shell tracks the AppKit accent in both appearances. Keep the saved
    // selection while its module is starting, disabled or unavailable.
    let appearance = computed(store::appearance_settings);
    let provider = computed(move || {
        let selected = appearance.get().theme?;
        store::module_themes()
            .into_iter()
            .find(|entry| entry.reference == selected)
            .map(|entry| entry.theme)
    });
    effect(move || {
        #[cfg(target_os = "macos")]
        let increased = contrast::increased();
        #[cfg(not(target_os = "macos"))]
        let increased = false;
        let theme =
            ui::palette::Theme::with_contrast(provider.get().as_ref(), accent_color(), increased);
        theme.apply(tokens_for_appearance(&appearance.get()));
    });

    {
        let _span = boot_log::span("boot.ui.install_menu");
        menu::install_application_menu();
    }
    {
        let _span = boot_log::span("boot.ui.install_menubar");
        ui::menubar::install_menubar_and_attention_surfaces();
    }
    // Modules read what the window shows, and their views are drawn again when it changes.
    factory_store::watch_window_for_module_views();
    // Runs still going learn which agents and models can't run a step as access changes, and
    // stop before their next step when one ahead can't (BRUK-105).
    factory_store::watch_run_access();
    // Work queue issues held back for a workflow that can't run start once it can (BRUK-106).
    factory_store::watch_held_back_work();
    // Each project's issue source is checked for new issues at launch and every few minutes,
    // whichever project is selected (BRUK-141).
    factory_store::watch_issue_checks();
    factory_store::tool_output::watch_retention();
    factory_store::watch_project_definitions();
    // A new chat's model goes back to Default once its agent changes on its own (BRUK-103).
    factory_store::watch_chat_new_model_agent();
    // Quitting and the updater's restart both come here. This Bruk counts as open until its
    // quit is done, so that another one quitting in the same process (tests run several) leaves
    // what this one started alone.
    let open = std::rc::Rc::new(factory_store::OpenBruk::hold());
    nsh_core::element::desktop::on_app_quit(move || {
        let open = std::rc::Rc::clone(&open);
        async move {
            // Runs, chats and everything else Bruk started end first, so an update swaps in once
            // they're gone.
            factory_store::shut_down_for_quit();
            store::finish_staged_update();
            if let Some(profile) = factory_store::close_idle_session() {
                sessions::discard_if_empty(&profile);
            }
            drop(open);
        }
    });

    // Clicking Bruk in the Dock brings its main window back, out of the Dock when it's minimized.
    nsh_core::element::desktop::on_reopen(|| store::main_window().focus());

    // The main window comes first: the size, the smallest size and the restored place that
    // `nsh.json` gives the app's window go to the first one it opens.
    view()
        .child(main_window())
        .child(ui::menubar::menubar_popover_window())
        .child(ui::preferences::preferences_window())
        .child(ui::licenses::licenses_window())
        .child(ui::documentation::documentation_window())
}

/// Bruk's main window. Closing it quits Bruk, whatever else is open.
fn main_window() -> impl IntoElement {
    let _span = boot_log::span("boot.ui.window_attrs");
    let mut title_bar = nsh_core::desktop::TitleBarOptions::default();
    title_bar.style = nsh_core::desktop::TitleBarStyle::Hidden;
    title_bar.height = Some(px(54.0));
    let mut attrs = nsh_core::desktop::WindowAttributes::default();
    attrs.title_bar = Some(title_bar);

    nsh_core::element::desktop::window()
        .id(store::MAIN_WINDOW_ID)
        .title(store::profile_title())
        .attributes(attrs)
        .on_open_change(|change| {
            if !change.open {
                nsh_core::element::desktop::quit();
            }
        })
        .content(main_window_content)
}

fn main_window_content() -> impl IntoElement {
    let _span = boot_log::span("boot.ui.build_root_view");
    store::hand_over_main_window();
    view()
        .flex_1()
        .bg(move || theme().background)
        .text_color(move || theme().foreground)
        .child(when(
            store::needs_home_setup,
            ui::home_setup::home_setup_view,
        ))
        .child(when(store::resetting, ui::home_setup::resetting_view))
        .child(when(
            || !store::needs_home_setup() && !store::resetting(),
            ui::shell,
        ))
}

#[cfg(test)]
mod tests {
    use nsh_core::element::AssetKind;

    use super::*;

    /// The builds `nsh` makes start in the native module, so it's where the binary has to look for
    /// the relay's flag for the module host to give agents the binary as the relay.
    #[test]
    fn the_native_module_makes_this_binary_the_relay_agents_are_given() {
        let _ = registry();
        assert_eq!(
            factory_modules::McpRelay::current_exe().unwrap(),
            factory_modules::McpRelay::new(
                std::env::current_exe().unwrap(),
                [factory_modules::bruk_mcp::MCP_RELAY_FLAG]
            )
        );
    }

    #[test]
    fn native_module_registry_bundles_all_embedded_fonts() {
        let registry = registry();
        let font_uris: Vec<&str> = registry
            .asset_files()
            .filter(|file| matches!(file.kind, AssetKind::Font))
            .map(|file| file.uri)
            .collect();

        assert_eq!(
            font_uris.len(),
            EMBEDDED_FONTS.len(),
            "expected native module registry to bundle all embedded Atkinson Hyperlegible fonts"
        );
        assert!(
            font_uris
                .iter()
                .any(|uri| uri.contains("AtkinsonHyperlegibleNext-Regular.otf")),
            "missing Atkinson Hyperlegible Next regular font in native module assets: {font_uris:?}"
        );
        assert!(
            font_uris
                .iter()
                .any(|uri| uri.contains("AtkinsonHyperlegibleMono-Regular.otf")),
            "missing Atkinson Hyperlegible Mono regular font in native module assets: {font_uris:?}"
        );
    }
}
