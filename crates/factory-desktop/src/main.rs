//! Native Shell macOS entry point (`cargo run`).

#[cfg(target_os = "macos")]
fn main() -> impl std::process::Termination {
    use nsh_platform_macos as platform;

    // Handle headless commands before opening the desktop or initializing logs.
    if let Some(code) = factory_mcp::run_if_asked(|| env!("CARGO_PKG_VERSION").to_owned()) {
        std::process::exit(code);
    }
    if let Some(code) = factory_licenses::run_if_asked() {
        std::process::exit(code);
    }
    // Started by an agent as the relay to Bruk's own MCP server: relay, and never start the app.
    if let Some(code) = factory_modules::McpRelay::run_if_asked() {
        std::process::exit(code);
    }

    factory_app::init_logging("cargo_main");
    let root = factory_app::with_embedded_fonts(platform::Root::of::<factory_app::App>());
    let icon = app_icon_path();
    factory_app::boot_log::event(
        "boot.run_app.enter",
        &format!("has_icon={}", icon.is_some()),
    );
    platform::run_app(
        platform::AppSource::Rust(root),
        platform::AppOptions {
            title: "Bruk".to_owned(),
            icon,
            size: (1360, 920),
            ..Default::default()
        },
    )
}

#[cfg(target_os = "macos")]
fn app_icon_path() -> Option<std::path::PathBuf> {
    let manifest_icon = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets")
        .join("icon.png");
    if manifest_icon.is_file() {
        return Some(manifest_icon);
    }

    let cwd_icon = std::path::PathBuf::from("assets").join("icon.png");
    cwd_icon.is_file().then_some(cwd_icon)
}

#[cfg(not(target_os = "macos"))]
compile_error!("factory-app is configured for macOS (AppKit via nsh-platform-macos).");
