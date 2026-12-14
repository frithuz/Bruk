//! Reverse requests target an operation-scoped callback on this connection.
//! Dropping the lease retires the handle without reusing its number.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};

use factory_module_api::{CancelRegistration, CancelToken};
use serde_json::Value;

use crate::{MAX_ID, MAX_PENDING, RpcError};

type Target = dyn Fn(Value) -> Result<Value, RpcError> + Send + Sync;

#[derive(Default)]
struct Registry {
    last: u64,
    closed: bool,
    entries: HashMap<u64, (&'static str, Arc<Target>)>,
}

#[derive(Default)]
pub struct Callbacks(Arc<Mutex<Registry>>);

/// Keep this alive until the last acknowledgement or cancellation.
pub struct Callback {
    id: u64,
    registry: Weak<Mutex<Registry>>,
    _registration: CancelRegistration,
}

impl Callback {
    pub fn id(&self) -> u64 {
        self.id
    }
}

fn remove(registry: &Weak<Mutex<Registry>>, id: u64) {
    if let Some(registry) = registry.upgrade() {
        // Dropping a callback may release other handles.
        let removed = registry.lock().unwrap().entries.remove(&id);
        drop(removed);
    }
}

impl Drop for Callback {
    fn drop(&mut self) {
        remove(&self.registry, self.id);
    }
}

impl Callbacks {
    pub fn register(
        &self,
        method: &'static str,
        cancel: &CancelToken,
        target: impl Fn(Value) -> Result<Value, RpcError> + Send + Sync + 'static,
    ) -> Result<Callback, RpcError> {
        if cancel.is_cancelled() {
            return Err(RpcError::cancelled());
        }
        let id = {
            let mut registry = self.0.lock().unwrap();
            if registry.closed {
                return Err(RpcError::disconnected());
            }
            if registry.last == MAX_ID || registry.entries.len() >= MAX_PENDING {
                return Err(RpcError::busy());
            }
            registry.last += 1;
            let id = registry.last;
            registry.entries.insert(id, (method, Arc::new(target)));
            id
        };
        let registry = Arc::downgrade(&self.0);
        let hook = registry.clone();
        let registration = cancel.on_cancel(move || remove(&hook, id));
        Ok(Callback {
            id,
            registry,
            _registration: registration,
        })
    }

    pub fn dispatch(&self, method: &str, mut params: Value) -> Result<Value, RpcError> {
        let id = params["handle"].as_u64().ok_or_else(RpcError::invalid)?;
        let value = params
            .get_mut("value")
            .ok_or_else(RpcError::invalid)?
            .take();
        let target = {
            let registry = self.0.lock().unwrap();
            let (expected, target) = registry.entries.get(&id).ok_or_else(RpcError::invalid)?;
            if method != *expected {
                return Err(RpcError::invalid());
            }
            target.clone()
        };
        target(value)
    }

    pub(crate) fn clear(&self) {
        let entries = {
            let mut registry = self.0.lock().unwrap();
            registry.closed = true;
            std::mem::take(&mut registry.entries)
        };
        drop(entries);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn method_and_lifetime_are_checked_before_a_callback() {
        let callbacks = Callbacks::default();
        let cancel = CancelToken::new();
        let first = callbacks
            .register("callback.progress", &cancel, Ok)
            .unwrap();
        let args = json!({"handle":first.id(),"value":{"done":1}});
        assert_eq!(
            callbacks
                .dispatch("callback.progress", args.clone())
                .unwrap(),
            json!({"done":1})
        );
        assert!(callbacks.dispatch("callback.exit", args.clone()).is_err());
        cancel.cancel();
        assert!(
            callbacks
                .dispatch("callback.progress", args.clone())
                .is_err()
        );
        let next = callbacks
            .register("callback.progress", &CancelToken::new(), Ok)
            .unwrap();
        assert_ne!(first.id(), next.id());
        let args = json!({"handle":next.id(),"value":{}});
        drop(next);
        assert!(callbacks.dispatch("callback.progress", args).is_err());
        callbacks.clear();
        assert!(
            callbacks
                .register("callback.progress", &CancelToken::new(), Ok)
                .is_err()
        );
    }
}
