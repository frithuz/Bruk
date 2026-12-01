//! Secrets kept in memory.

use std::{collections::BTreeMap, sync::Mutex};

use super::lock;
use crate::{
    ModuleError,
    secret::SecretString,
    services::{SecretsService, check_secret_name},
};

/// A [`SecretsService`] in memory, for tests. It checks names as Bruk does.
#[derive(Debug, Default)]
pub struct MemorySecretsService {
    /// By name: the label and the value.
    values: Mutex<BTreeMap<String, (String, SecretString)>>,
}

impl MemorySecretsService {
    pub fn new() -> Self {
        Self::default()
    }

    /// The value kept as `name`.
    pub fn value(&self, name: &str) -> Option<String> {
        lock(&self.values)
            .get(name)
            .map(|(_, value)| value.expose().to_owned())
    }

    /// The label the secret called `name` was kept with.
    pub fn label(&self, name: &str) -> Option<String> {
        lock(&self.values).get(name).map(|(label, _)| label.clone())
    }

    /// The names of the secrets kept.
    pub fn names(&self) -> Vec<String> {
        lock(&self.values).keys().cloned().collect()
    }

    /// Keeps `value` as `name`, as if the module had kept it earlier.
    pub fn insert(&self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        lock(&self.values).insert(name.clone(), (name, SecretString::new(value)));
    }
}

impl SecretsService for MemorySecretsService {
    fn get(&self, name: &str) -> Result<Option<SecretString>, ModuleError> {
        check_secret_name(name)?;
        Ok(lock(&self.values).get(name).map(|(_, value)| value.clone()))
    }

    fn set(&self, name: &str, label: &str, value: &SecretString) -> Result<(), ModuleError> {
        check_secret_name(name)?;
        lock(&self.values).insert(name.to_owned(), (label.to_owned(), value.clone()));
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), ModuleError> {
        check_secret_name(name)?;
        lock(&self.values).remove(name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{Capability, ModuleError, ModuleId, secret::SecretString, testing::TestHost};

    #[test]
    fn secrets_need_the_capability_and_a_plain_name() {
        let dir = tempfile::tempdir().unwrap();
        let id = ModuleId::from_static("acme.agent");
        let host = TestHost::new(id.clone(), dir.path()).with_capabilities([Capability::Secrets]);
        let ctx = host.context();
        let key = SecretString::new("sk-test-0123456789");
        ctx.secrets().set("api-key", "Agent API key", &key).unwrap();
        assert_eq!(ctx.secrets().get("api-key").unwrap(), Some(key));
        assert_eq!(
            host.secrets().label("api-key").as_deref(),
            Some("Agent API key")
        );
        assert!(matches!(
            ctx.secrets().get("API key"),
            Err(ModuleError::InvalidInput { .. })
        ));
        ctx.secrets().delete("api-key").unwrap();
        ctx.secrets().delete("api-key").unwrap();
        assert_eq!(ctx.secrets().get("api-key").unwrap(), None);

        let without = TestHost::new(id, dir.path()).with_capabilities([Capability::Storage]);
        assert!(matches!(
            without.context().secrets().get("api-key"),
            Err(ModuleError::Denied { .. })
        ));
    }
}
