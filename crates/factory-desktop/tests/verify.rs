//! The same command checks run against the standalone verifier. Set
//! BRUK_VERIFY_APP to the executable in a packaged Dev or Release app to
//! exercise Native Shell's entry point instead of the Cargo desktop binary.
#[path = "../../factory-verify/tests/command/cases.rs"]
mod cases;

fn command() -> factory_types::ChildCommand {
    let binary = std::env::var_os("BRUK_VERIFY_APP")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_factory-desktop").into());
    factory_types::ChildCommand::new(binary).arg("verify")
}
