//! Settings kept in memory.

use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde_json::Value;

use super::lock;
use crate::{
    services::{SettingsScope, SettingsStore, StorageError},
    settings::SettingsMap,
};

/// A [`SettingsStore`] in memory, for tests.
#[derive(Debug, Default)]
pub struct MemorySettingsStore {
    values: Mutex<BTreeMap<SettingsScope, SettingsMap>>,
    saves: AtomicUsize,
}

impl MemorySettingsStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// What is stored for `scope`.
    pub fn get(&self, scope: SettingsScope) -> SettingsMap {
        lock(&self.values).get(&scope).cloned().unwrap_or_default()
    }

    /// Replaces what is stored for `scope`, as if someone had saved the settings page.
    pub fn set(&self, scope: SettingsScope, values: SettingsMap) {
        lock(&self.values).insert(scope, values);
    }

    /// Sets one value for `scope`.
    pub fn set_value(&self, scope: SettingsScope, key: impl Into<String>, value: impl Into<Value>) {
        lock(&self.values)
            .entry(scope)
            .or_default()
            .insert(key.into(), value.into());
    }

    /// How many times the module called [`SettingsStore::save`].
    pub fn save_count(&self) -> usize {
        self.saves.load(Ordering::SeqCst)
    }
}

impl SettingsStore for MemorySettingsStore {
    fn load(&self, scope: SettingsScope) -> Result<SettingsMap, StorageError> {
        Ok(self.get(scope))
    }

    fn save(&self, scope: SettingsScope, values: &SettingsMap) -> Result<(), StorageError> {
        self.set(scope, values.clone());
        self.saves.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
