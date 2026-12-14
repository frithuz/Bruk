use std::sync::Arc;

use api::settings::{Field, FieldKind, SettingsSchema, SettingsSection};
use factory_module_sdk::{api, run};

fn main() -> Result<(), factory_module_sdk::RpcError> {
    run(Notes)
}

struct Notes;

impl api::Module for Notes {
    fn manifest(&self) -> api::ModuleManifest {
        api::ModuleManifest::new(
            api::ModuleId::from_static("acme.notes"),
            "Notes",
            env!("CARGO_PKG_VERSION"),
        )
        .with_capability(api::Capability::Settings)
        .with_settings_pane()
    }

    fn init(&self, _ctx: &api::ModuleContext) -> Result<(), api::ModuleError> {
        eprintln!("Notes initialized");
        Ok(())
    }

    fn settings_handler(&self) -> Option<Arc<dyn api::ModuleSettingsHandler>> {
        Some(Arc::new(Notes))
    }

    fn shutdown(&self) -> Result<(), api::ModuleError> {
        eprintln!("Notes stopped");
        Ok(())
    }
}

impl api::ModuleSettingsHandler for Notes {
    fn settings_schema(
        &self,
        _ctx: &api::ModuleContext,
    ) -> Result<SettingsSchema, api::ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("defaults", "Defaults").with_item(Field::new(
                "title",
                "Note title",
                FieldKind::text(),
            )),
        ))
    }
}
