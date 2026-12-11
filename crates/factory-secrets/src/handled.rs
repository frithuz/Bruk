//! The app secrets Bruk has read since it started: each value it reads, for whatever reason, is
//! kept until Bruk quits, so what modules say never shows it, even after the secret changes or
//! goes, since a module may already have it.
//!
//! Nothing is read for this: a secret Bruk hasn't read isn't here.

use std::sync::{Arc, PoisonError, RwLock};

use secrecy::{ExposeSecret, SecretString};

use super::{
    redactor::{MIN_REDACT_CHARS, SecretRedactor},
    store::{SecretError, SecretStore, StoreStatus},
};

/// The values of the secrets Bruk has read, each under the label it's replaced with
/// (`[secret:<label>]`), as a redactor that grows with each new one. Shared between the secret
/// resolvers that read them and the module host, which removes them from what modules say.
#[derive(Default)]
pub struct HandledSecrets {
    redactor: RwLock<Arc<SecretRedactor>>,
}

impl std::fmt::Debug for HandledSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HandledSecrets")
            .field("redactor", &self.redactor())
            .finish()
    }
}

impl HandledSecrets {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Keeps `value` until Bruk quits, under `label`: the secret's name for a project's or the
    /// app's secrets, `internal` for Bruk's own credentials. A value already kept keeps its label,
    /// and one shorter than [`MIN_REDACT_CHARS`] isn't kept, as no redactor removes it.
    pub fn add(&self, label: &str, value: &SecretString) {
        let raw = value.expose_secret();
        if raw.chars().count() < MIN_REDACT_CHARS || self.redactor().covers(raw) {
            return;
        }
        let mut redactor = self
            .redactor
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        // Another thread may have added it meanwhile.
        if !redactor.covers(raw) {
            *redactor = Arc::new(redactor.with_raw_pairs([(label.to_owned(), raw.to_owned())]));
        }
    }

    /// A redactor for every value kept so far.
    pub fn redactor(&self) -> Arc<SecretRedactor> {
        Arc::clone(&self.redactor.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// `text` with every value kept so far removed.
    pub fn redact(&self, text: &str) -> String {
        self.redactor().redact(text)
    }

    /// `store`, with every value read from it kept here (as `internal`): for the store secret
    /// managers read their own credentials from (a command manager's variables), which nothing
    /// else reads.
    pub fn watching(self: &Arc<Self>, store: Arc<dyn SecretStore>) -> Arc<dyn SecretStore> {
        Arc::new(Watched {
            store,
            handled: Arc::clone(self),
        })
    }
}

/// A [`SecretStore`] that keeps every value read from it in [`HandledSecrets`].
struct Watched {
    store: Arc<dyn SecretStore>,
    handled: Arc<HandledSecrets>,
}

impl SecretStore for Watched {
    fn status(&self) -> StoreStatus {
        self.store.status()
    }

    fn get(&self, account_key: &str) -> Result<Option<SecretString>, SecretError> {
        let value = self.store.get(account_key)?;
        if let Some(value) = &value {
            self.handled.add("internal", value);
        }
        Ok(value)
    }

    fn set(&self, account_key: &str, label: &str, value: &SecretString) -> Result<(), SecretError> {
        self.store.set(account_key, label, value)
    }

    fn update_label(&self, account_key: &str, label: &str) -> Result<(), SecretError> {
        self.store.update_label(account_key, label)
    }

    fn delete(&self, account_key: &str) -> Result<(), SecretError> {
        self.store.delete(account_key)
    }

    fn account_keys(&self, prefix: &str) -> Result<Vec<String>, SecretError> {
        self.store.account_keys(prefix)
    }

    fn is_memory(&self) -> bool {
        self.store.is_memory()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::MemoryStore;

    fn secret(value: &str) -> SecretString {
        SecretString::from(value.to_owned())
    }

    #[test]
    fn values_are_kept_once_under_the_label_they_were_first_read_with() {
        let handled = HandledSecrets::new();
        assert!(handled.redactor().is_empty());
        assert_eq!(handled.redact("nothing to hide"), "nothing to hide");

        handled.add("LINEAR_TOKEN", &secret("lin_api_0123456789"));
        handled.add("internal", &secret("ghp_0123456789abcdef"));
        // Read again under another name, it keeps its first label.
        handled.add("OTHER", &secret("lin_api_0123456789"));
        // Too short for any redactor to remove.
        handled.add("PIN", &secret("1234"));

        assert_eq!(
            handled.redact("lin_api_0123456789 ghp_0123456789abcdef 1234"),
            "[secret:LINEAR_TOKEN] [secret:internal] 1234"
        );
        // The redactor handed out before a value was added stays as it was.
        let before = handled.redactor();
        handled.add("NEW_KEY", &secret("sk-new-0123456789"));
        assert!(before.redact("sk-new-0123456789").contains("sk-new"));
        assert!(!handled.redact("sk-new-0123456789").contains("sk-new"));
    }

    #[test]
    fn values_added_from_many_threads_are_all_kept() {
        let handled = HandledSecrets::new();
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let handled = Arc::clone(&handled);
                std::thread::spawn(move || {
                    handled.add("KEY", &secret(&format!("secret-value-{n}-0123456789")));
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        for n in 0..8 {
            let value = format!("secret-value-{n}-0123456789");
            assert_eq!(handled.redact(&value), "[secret:KEY]");
        }
    }

    /// Counts the reads that reach the store.
    struct Counting {
        store: MemoryStore,
        reads: AtomicUsize,
    }

    impl SecretStore for Counting {
        fn status(&self) -> StoreStatus {
            self.store.status()
        }
        fn get(&self, account_key: &str) -> Result<Option<SecretString>, SecretError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.store.get(account_key)
        }
        fn set(&self, key: &str, label: &str, value: &SecretString) -> Result<(), SecretError> {
            self.store.set(key, label, value)
        }
        fn update_label(&self, key: &str, label: &str) -> Result<(), SecretError> {
            self.store.update_label(key, label)
        }
        fn delete(&self, key: &str) -> Result<(), SecretError> {
            self.store.delete(key)
        }
        fn account_keys(&self, prefix: &str) -> Result<Vec<String>, SecretError> {
            self.store.account_keys(prefix)
        }
        fn is_memory(&self) -> bool {
            self.store.is_memory()
        }
    }

    #[test]
    fn a_watched_store_keeps_what_is_read_from_it_and_nothing_else() {
        let counting = Arc::new(Counting {
            store: MemoryStore::new(),
            reads: AtomicUsize::new(0),
        });
        counting
            .set("db:op-token", "token", &secret("ops_service_account_0123"))
            .unwrap();
        counting
            .set("db:unread", "other", &secret("never_read_0123456789"))
            .unwrap();
        let handled = HandledSecrets::new();
        let watched = handled.watching(counting.clone());
        assert!(watched.is_memory());

        assert!(watched.get("db:missing").unwrap().is_none());
        assert_eq!(
            watched.get("db:op-token").unwrap().unwrap().expose_secret(),
            "ops_service_account_0123"
        );
        assert_eq!(counting.reads.load(Ordering::SeqCst), 2);
        assert_eq!(
            handled.redact("ops_service_account_0123 never_read_0123456789"),
            "[secret:internal] never_read_0123456789"
        );

        // Writing and deleting through it pass straight on.
        watched
            .set("db:new", "new", &secret("written_value_0123"))
            .unwrap();
        watched.delete("db:op-token").unwrap();
        assert!(counting.get("db:op-token").unwrap().is_none());
        assert!(handled.redact("written_value_0123").contains("written"));
        // What it kept stays after the secret goes.
        assert_eq!(
            handled.redact("ops_service_account_0123"),
            "[secret:internal]"
        );
    }
}
