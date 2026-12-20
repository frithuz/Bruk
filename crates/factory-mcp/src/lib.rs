//! Headless, read-only help. No desktop loggers or settings on this path.
mod agents;
mod checkout;
mod config;
mod diagnosis;
mod docs;
mod draft;
mod examples;
mod expressions;
mod guides;
mod intake;
mod operations;
mod projects;
mod runs;
mod server;
mod simulation;
mod themes;
mod workflows;

use rmcp::{
    ServiceExt,
    transport::{async_rw::AsyncRwTransport, stdio},
};

pub fn run_if_asked(version: impl FnOnce() -> String) -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    match args.next()?.to_str()? {
        "theme" => return Some(themes::run(args)),
        "mcp" => {}
        _ => return None,
    }
    let mut app_data = false;
    let mut checkout = None;
    while let Some(arg) = args.next() {
        if arg == "--app-data" && !app_data {
            app_data = true;
        } else if arg == "--checkout" && checkout.is_none() {
            checkout = args
                .next()
                .and_then(|path| checkout::Checkout::open(path.into()).ok());
            if checkout.is_none() {
                eprintln!("Choose an accessible absolute checkout directory.");
                return Some(2);
            }
        } else {
            eprintln!("Usage: Bruk mcp [--app-data] [--checkout /absolute/path]");
            return Some(2);
        }
    }
    let saved = app_data.then(factory_storage::storage::inspection::Saved::system);
    // Installed module guides are part of the manual with no flag. Reading them never
    // creates the Bruk folder or starts a module.
    let modules = factory_config::profile::existing_release_modules().ok();
    // Even a panic in a parser must not log an argument or an excerpt.
    std::panic::set_hook(Box::new(|_| eprintln!("Bruk mcp: internal error")));
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .thread_stack_size(8 * 1024 * 1024)
        .enable_all()
        .build()
    else {
        return Some(1);
    };
    let status = runtime.block_on(async {
        let (input, output) = stdio();
        let transport =
            AsyncRwTransport::new_server(input, output).with_max_line_length(256 * 1024);
        let Ok(service) = server::Help::new(version(), saved, checkout, modules)
            .serve(transport)
            .await
        else {
            return 1;
        };
        i32::from(service.waiting().await.is_err())
    });
    runtime.shutdown_background();
    Some(status)
}

// Only display short labels from saved settings and checkout metadata.
fn label(text: &str) -> &str {
    if text.len() > 128
        || text.starts_with(['/', '~'])
        || text.contains("://")
        || text.contains("../")
        || text.contains('\\')
        || text.chars().any(char::is_control)
    {
        "[withheld]"
    } else {
        text
    }
}
