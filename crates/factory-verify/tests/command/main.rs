mod cases;

fn command() -> factory_types::ChildCommand {
    factory_types::ChildCommand::new(env!("CARGO_BIN_EXE_bruk-verify"))
}
