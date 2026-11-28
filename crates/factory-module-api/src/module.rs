//! The trait every module implements.

use std::sync::Arc;

use crate::{ModuleContext, ModuleError, ModuleManifest, agent::AgentProvider};

/// A Bruk module.
///
/// The host loads a module in this order:
///
/// 1. [`Module::manifest`]. The host checks it with
///    [`ModuleManifest::validate`] and its API version with
///    [`ApiVersion::check_supports`](crate::ApiVersion::check_supports), and refuses the module if
///    either fails. Keep it cheap and return the same manifest every time.
/// 2. [`Module::init`], once, with the module's [`ModuleContext`]. Keep a clone of the context
///    if the module needs host services later.
/// 3. One method per contribution point, such as [`Module::agent_providers`]. What they return
///    has to match [`ModuleManifest::contributions`].
/// 4. [`Module::shutdown`], once, when the module is turned off or Bruk quits, after every
///    session it opened has been closed.
///
/// New contribution points arrive as new methods with defaults, so a module only implements the
/// ones it contributes to.
pub trait Module: Send + Sync {
    fn manifest(&self) -> ModuleManifest;

    fn init(&self, _ctx: &ModuleContext) -> Result<(), ModuleError> {
        Ok(())
    }

    fn shutdown(&self) -> Result<(), ModuleError> {
        Ok(())
    }

    /// The module's agents (`agent.provider`), one per id in
    /// [`ContributionManifest::agent_providers`](crate::ContributionManifest::agent_providers).
    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        Vec::new()
    }
}
