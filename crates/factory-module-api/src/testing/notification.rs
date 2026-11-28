//! Notifications kept in memory.

use std::{collections::BTreeMap, sync::Mutex};

use super::lock;
use crate::{
    ModuleError,
    services::{Notification, NotificationService},
};

#[derive(Debug, Default)]
struct State {
    active: BTreeMap<String, Notification>,
    posted: Vec<Notification>,
    cleared: Vec<String>,
}

/// A [`NotificationService`] that remembers what was posted and cleared, for tests.
#[derive(Debug, Default)]
pub struct MemoryNotificationService {
    state: Mutex<State>,
}

impl MemoryNotificationService {
    pub fn new() -> Self {
        Self::default()
    }

    /// Notifications posted and not cleared since, by dedupe key.
    pub fn active(&self) -> Vec<Notification> {
        lock(&self.state).active.values().cloned().collect()
    }

    pub fn get(&self, dedupe_key: &str) -> Option<Notification> {
        lock(&self.state).active.get(dedupe_key).cloned()
    }

    /// Every notification posted, in order, including replaced and cleared ones.
    pub fn posted(&self) -> Vec<Notification> {
        lock(&self.state).posted.clone()
    }

    /// Every key passed to [`NotificationService::clear`], in order.
    pub fn cleared(&self) -> Vec<String> {
        lock(&self.state).cleared.clone()
    }
}

impl NotificationService for MemoryNotificationService {
    fn notify(&self, notification: Notification) -> Result<(), ModuleError> {
        let mut state = lock(&self.state);
        state.posted.push(notification.clone());
        state
            .active
            .insert(notification.dedupe_key.clone(), notification);
        Ok(())
    }

    fn clear(&self, dedupe_key: &str) -> Result<(), ModuleError> {
        let mut state = lock(&self.state);
        state.active.remove(dedupe_key);
        state.cleared.push(dedupe_key.to_owned());
        Ok(())
    }
}
