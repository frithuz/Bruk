//! The package manifest is also the program's declaration. Edit it and rebuild.
use factory_module_sdk::{api, run};

struct Studio;

impl api::Module for Studio {
    fn manifest(&self) -> api::ModuleManifest {
        let package: serde_json::Value =
            serde_json::from_str(include_str!("../themes/module.json")).unwrap();
        serde_json::from_value(package["manifest"].clone()).unwrap()
    }
}

fn main() -> Result<(), factory_module_sdk::RpcError> {
    run(Studio)
}
