# The crate

## Standalone executable

Follow [Build a standalone module](standalone.md) to package a Rust command and settings
pane. For an existing executable, add the [Rust SDK](../../crates/factory-module-sdk/src/lib.rs)
from a neighbouring Bruk checkout. Use one revision for the SDK, protocol and module API.

```toml
[dependencies]
factory-module-sdk = { path = "../Bruk/crates/factory-module-sdk" }
```

The SDK re-exports the [module API](../../crates/factory-module-api/src/lib.rs) as
`factory_module_sdk::api`. Implement `api::Module` and pass your module to `run`. If a
[contribution guide](README.md#contribution-guides) imports `factory_module_api`, add
`use factory_module_sdk::api as factory_module_api;` or keep a direct dependency on that
checkout's `crates/factory-module-api`.

```rust
fn main() -> Result<(), factory_module_sdk::RpcError> {
    factory_module_sdk::run(Notes)
}
```

The SDK handles the [handshake](protocol.md#before-registration), requests, callbacks and
shutdown. Reserve stdin and stdout for the SDK. Send diagnostics to stderr. For optional
protocol features such as [operation verification](verification.md#offering-a-verifier-from-a-local-module),
use `run_with_features` and match both feature lists in `module.json`.

See the [Notes example](../../examples/native-module/src/main.rs) and its
[package manifest](../../examples/native-module/module.json). After `pnpm install`, run
`pnpm test:native-sdk` in the Bruk checkout to build and test the examples offline. An
independent host compares Notes' replies with the published protocol, then checks what
happens on shutdown and disconnection. The suite also exercises Relay, Vault and Archive
with fake services. Use the [conformance checks](testing.md#check-a-standalone-program)
on your own package.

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

A built-in module crate may depend on `factory-module-api`, shared libraries that depend
only on it (`factory-acp`) and external crates. Keep other `factory-*` crates, including Bruk's
UI, out of all dependency tables, even development dependencies.

The crate's root implements `Module`. Here is a simplified example from the
[Codex module](../../crates/factory-module-codex/src/lib.rs).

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
