# The crate

## Standalone executable

Add the SDK from a Bruk checkout to your executable's dependencies. Keep the checkout
at a single revision so the SDK, wire contract and module API stay compatible.

```toml
[dependencies]
factory-module-sdk = { path = "../Bruk/crates/factory-module-sdk" }
```

The SDK re-exports its matching module API as `factory_module_sdk::api`. Implement
`api::Module` and pass the instance to `run`. An existing module can keep its direct
dependency on the same checkout's `crates/factory-module-api`.

```rust
fn main() -> Result<(), factory_module_sdk::RpcError> {
    factory_module_sdk::run(Notes)
}
```

See the [standalone Notes example](../../examples/native-module/src/main.rs) and its
[package manifest](../../examples/native-module/module.json). Run
`python3 scripts/test-native-sdk.py` in a Bruk checkout with dependencies installed
to build it offline and exercise the [handshake](protocol.md#before-registration).
Use stderr for diagnostics. The SDK owns stdin and stdout until shutdown.

## Built-in module library

A built-in module is a library crate named `factory-module-<name>`.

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
