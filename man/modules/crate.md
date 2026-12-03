# The crate

A module is a library crate named `factory-module-<name>`:

```toml
[package]
name = "factory-module-codex"
version.workspace = true
edition.workspace = true
publish.workspace = true

[dependencies]
factory-module-api.workspace = true
factory-acp.workspace = true          # the shared ACP client, for agents that speak ACP
serde_json.workspace = true
toml.workspace = true
tempfile.workspace = true
```

A module crate may depend on `factory-module-api`, on shared libraries that themselves depend only
on it (`factory-acp`), and on external crates. It never depends on another `factory-*` crate,
Bruk's UI crates included, in any dependency table, dev-dependencies included; CI checks this
(`scripts/check-module-boundaries.py`). Everything a module needs from Bruk comes through the
API.

The crate's root implements `Module`:

```rust
use std::sync::Arc;

use factory_module_api::{
    AgentProviderId, Capability, Module, ModuleId, ModuleManifest, agent::AgentProvider,
};

pub struct CodexModule;

impl Module for CodexModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("bruk.codex"), "Codex", env!("CARGO_PKG_VERSION"))
            .with_description("OpenAI's Codex, over the Agent Client Protocol.")
            .with_capability(Capability::process_with_login_shell_path())
            .with_capability(Capability::Storage)
            .with_capability(Capability::Settings)
            .with_capability(Capability::network([
                "cdn.agentclientprotocol.com",
                "nodejs.org",
                "registry.npmjs.org",
            ]))
            .with_agent_provider(AgentProviderId::from_static("codex"))
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::new(CodexAgent::default())]
    }
}
```
