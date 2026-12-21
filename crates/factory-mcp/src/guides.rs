//! The manual with installed module guides, read offline from each package on every request so
//! installs, updates and removals show up without restarting the server. Never starts a module.
use std::path::Path;

use factory_manual::Catalog;
use factory_modules::packages::{discover, manual_catalog};
use serde_json::{Value, json};

/// Refresh installed packages on each call. Built-in guides work even before first launch.
pub fn catalog(modules: Option<&Path>) -> Catalog {
    let packages = modules.map(discover).unwrap_or_default().packages;
    manual_catalog(packages.iter())
}

/// The contributing module of a guide page, or null for Bruk's own pages.
pub fn module(page: &factory_manual::Page) -> Value {
    page.module
        .as_ref()
        .map_or(Value::Null, |m| json!({"id": m.id, "name": m.name}))
}
