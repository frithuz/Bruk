//! Rust counterpart of protocol/1.0/examples/acme.probe/bin/probe.
use std::sync::Arc;

use api::{
    commands::{CommandContribution, CommandHandler, CommandOutcome, CommandRequest},
    services::HttpRequest,
};
use factory_module_sdk::{api, run_with_features};

fn main() -> Result<(), factory_module_sdk::RpcError> {
    run_with_features(Probe, &["operation.verify"], &[])
}

struct Probe;

impl api::Module for Probe {
    fn manifest(&self) -> api::ModuleManifest {
        api::ModuleManifest::new(
            api::ModuleId::from_static("acme.probe"),
            "Probe",
            env!("CARGO_PKG_VERSION"),
        )
        .with_capability(api::Capability::network(["probe.invalid"]))
        .with_command(CommandContribution::new(
            api::CommandId::from_static("probe"),
            "Probe",
        ))
    }

    fn command_handler(&self) -> Option<Arc<dyn CommandHandler>> {
        Some(Arc::new(Probe))
    }
}

impl CommandHandler for Probe {
    fn run_command(
        &self,
        ctx: &api::ModuleContext,
        request: CommandRequest,
        cancel: &api::CancelToken,
    ) -> Result<CommandOutcome, api::ModuleError> {
        if request.command.as_str() != "probe" {
            return Err(api::ModuleError::other("Unknown command"));
        }
        let response = ctx
            .http()
            .get(HttpRequest::get("https://probe.invalid/"), cancel)?;
        Ok(CommandOutcome::done().with_message(format!("HTTP {}", response.status)))
    }
}
