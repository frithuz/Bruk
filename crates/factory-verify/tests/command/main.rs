mod cases;

fn command() -> factory_types::ChildCommand {
    // The release pipeline runs this same suite against the distribution file.
    let binary = std::env::var_os("BRUK_VERIFY_BIN")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_bruk-verify").into());
    factory_types::ChildCommand::new(binary)
}
