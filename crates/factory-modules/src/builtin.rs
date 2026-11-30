//! The modules compiled into Bruk.

use std::sync::Arc;

use factory_module_api::Module;

/// Bruk's built-in modules, in load order: the agent modules (`factory-module-claude`,
/// `factory-module-codex`, `factory-module-antigravity`), each built against
/// `factory-module-api` exactly as a module from outside Bruk would be.
///
/// Built-in modules are trusted: they may ask for network access to any host. Everything else
/// about them is checked the same way as for any module.
pub fn builtin_modules() -> Vec<Arc<dyn Module>> {
    vec![
        Arc::new(factory_module_claude::ClaudeModule::new()),
        Arc::new(factory_module_codex::CodexModule::new()),
        Arc::new(factory_module_antigravity::AntigravityModule::new()),
    ]
}
