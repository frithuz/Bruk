//! Native Shell macOS entry point (`cargo run`).

#[cfg(target_os = "macos")]
fn main() -> impl std::process::Termination {
    use nsh_platform_macos as platform;

    factory_app::startup::helpers(|| env!("CARGO_PKG_VERSION").to_owned());
    let data_dir = factory_app::startup::prepare();
    let channel = factory_app::Channel::current();
    factory_app::init_logging("cargo_main");
    let root = factory_app::with_embedded_fonts(
        platform::Root::of::<factory_app::App>()
            .app_id(channel.identifier())
            .main_window_json(r#"{"restoreBounds": false}"#),
    );
    let icon = app_icon_path();
    factory_app::boot_log::event(
        "boot.run_app.enter",
        &format!("has_icon={}", icon.is_some()),
    );
    platform::run_app(
        platform::AppSource::Rust(root),
        platform::AppOptions {
            title: channel.name().to_owned(),
            app_id: channel.identifier().to_owned(),
            data_dir,
            icon,
            size: (1360, 920),
            ..Default::default()
        },
    )
}

#[cfg(target_os = "macos")]
fn app_icon_path() -> Option<std::path::PathBuf> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(factory_app::Channel::current().icon());
    path.is_file().then_some(path)
}

#[cfg(not(target_os = "macos"))]
compile_error!("factory-app is configured for macOS (AppKit via nsh-platform-macos).");
