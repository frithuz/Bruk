use std::{env, fs, path::Path, sync::Arc};

use api::{
    commands::{CommandContribution, CommandHandler, CommandOutcome, CommandRequest},
    services::SettingsScope,
    settings::{Field, FieldKind, SettingsSchema, SettingsSection},
};
use factory_module_sdk::{api, run};

const DEFAULT_NAME: &str = "World";

fn main() -> Result<(), factory_module_sdk::RpcError> {
    run(Greeting)
}

struct Greeting;

impl api::Module for Greeting {
    fn manifest(&self) -> api::ModuleManifest {
        api::ModuleManifest::new(
            api::ModuleId::from_static("acme.greeting"),
            "Greeting",
            env!("CARGO_PKG_VERSION"),
        )
        .with_capability(api::Capability::Settings)
        .with_settings_pane()
        .with_command(CommandContribution::new(
            api::CommandId::from_static("greet"),
            "Show greeting",
        ))
    }

    fn settings_handler(&self) -> Option<Arc<dyn api::ModuleSettingsHandler>> {
        Some(Arc::new(Greeting))
    }

    fn command_handler(&self) -> Option<Arc<dyn CommandHandler>> {
        Some(Arc::new(Greeting))
    }
}

impl api::ModuleSettingsHandler for Greeting {
    fn settings_schema(
        &self,
        _ctx: &api::ModuleContext,
    ) -> Result<SettingsSchema, api::ModuleError> {
        let field = Field::new("name", "Name", FieldKind::text()).with_default(DEFAULT_NAME);
        Ok(SettingsSchema::new()
            .with_section(SettingsSection::new("defaults", "Defaults").with_item(field)))
    }
}

impl CommandHandler for Greeting {
    fn run_command(
        &self,
        ctx: &api::ModuleContext,
        request: CommandRequest,
        cancel: &api::CancelToken,
    ) -> Result<CommandOutcome, api::ModuleError> {
        if request.command.as_str() != "greet" {
            return Err(api::ModuleError::invalid_input("Unknown command"));
        }
        if cancel.is_cancelled() {
            return Err(api::ModuleError::Cancelled);
        }

        // The host stores only saved values. Use the same default as the pane.
        let settings = ctx.settings().load(SettingsScope::Global)?;
        let name = settings
            .get("name")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(DEFAULT_NAME);

        // Locate resources relative to bin/greeting, regardless of the working directory.
        let executable = env::current_exe()
            .map_err(|_| api::ModuleError::other("Cannot locate the greeting executable"))?;
        let package = executable
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| api::ModuleError::other("Cannot locate the greeting package"))?;
        let template = fs::read_to_string(package.join("resources/greeting.txt"))
            .map_err(|_| api::ModuleError::other("Cannot read resources/greeting.txt"))?;
        Ok(CommandOutcome::done().with_message(template.trim_end().replace("{name}", name)))
    }
}
