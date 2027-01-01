//! Logging for modules: secrets are removed from every line, which then goes to Bruk's log under
//! `bruk::module::<module id>` (the `modules` category in macOS Unified Logging).

use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicU64, Ordering},
};

use factory_module_api::{
    ModuleId,
    services::{LogLevel, LogService},
    settings::{SettingsItem, SettingsSchema},
    steps::StepExecOutcome,
};
use factory_secrets::{HandledSecrets, SecretRedactor};

use crate::lock;

/// The redactors of every live session and of the secrets each module kept or read, plus
/// Bruk's: one for its own credentials, and the app secrets it has read, which grow as it reads
/// them. Anything a module logs or posts passes through all of them.
#[derive(Default)]
pub(crate) struct ActiveRedactors {
    next: AtomicU64,
    // Keep both old and current credential values masked across reconnects.
    pub(crate) module_values: HandledSecrets,
    sessions: Mutex<Vec<(u64, Arc<SecretRedactor>)>>,
    app: RwLock<Option<Arc<SecretRedactor>>>,
    /// The app secrets Bruk has read, each kept until it quits.
    handled: RwLock<Option<Arc<HandledSecrets>>>,
}

impl ActiveRedactors {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn set_app(&self, redactor: Option<Arc<SecretRedactor>>) {
        *self
            .app
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = redactor;
    }

    pub(crate) fn set_handled(&self, handled: Option<Arc<HandledSecrets>>) {
        *self
            .handled
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = handled;
    }

    /// Adds a session's redactor until the lease is dropped.
    pub(crate) fn register(self: &Arc<Self>, redactor: Arc<SecretRedactor>) -> RedactorLease {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        lock(&self.sessions).push((id, redactor));
        RedactorLease {
            redactors: Arc::clone(self),
            id,
        }
    }

    /// Redacts every string in `value`'s JSON form; `value` as it was if it doesn't survive the
    /// round trip.
    pub(crate) fn redact_value<T>(&self, value: T) -> T
    where
        T: serde::Serialize + serde::de::DeserializeOwned,
    {
        self.try_redact_value(&value).unwrap_or(value)
    }

    /// Reject an unrepresentable redaction when sending data to the
    /// window or an external service would otherwise expose the original.
    pub(crate) fn try_redact_value<T>(&self, value: &T) -> Option<T>
    where
        T: serde::Serialize + serde::de::DeserializeOwned,
    {
        fn walk(redactors: &ActiveRedactors, json: &mut serde_json::Value) {
            match json {
                serde_json::Value::String(text) => *text = redactors.redact(text),
                serde_json::Value::Array(items) => {
                    for item in items {
                        walk(redactors, item);
                    }
                }
                serde_json::Value::Object(map) => {
                    for (key, item) in map.iter_mut() {
                        if !item.is_null() && factory_secrets::is_secret_field(key) {
                            *item = serde_json::Value::String("[secret:internal]".into());
                        } else if !item.is_string()
                            || !matches!(key.as_str(), "kind" | "type" | "state")
                        {
                            walk(redactors, item);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut json = serde_json::to_value(value).ok()?;
        walk(self, &mut json);
        serde_json::from_value(json).ok()
    }

    pub(crate) fn settings_schema(&self, mut schema: SettingsSchema) -> Option<SettingsSchema> {
        // In the typed schema private_input is a prompt, never a submission.
        // A module cannot opt a payload out of masking by naming it "action".
        // Keep field and action IDs stable even when a short token matches one.
        for section in &mut schema.sections {
            section.title = self.redact(&section.title);
            section.description = section.description.as_deref().map(|s| self.redact(s));
            for item in &mut section.items {
                match item {
                    SettingsItem::Action(action) => {
                        action.label = self.redact(&action.label);
                        action.description = action.description.as_deref().map(|s| self.redact(s));
                        action.private_input =
                            action.private_input.as_deref().map(|s| self.redact(s));
                    }
                    SettingsItem::Field(field) => {
                        field.label = self.redact(&field.label);
                        field.description = field.description.as_deref().map(|s| self.redact(s));
                        field.default = self.try_redact_value(&field.default)?;
                        field.kind = self.try_redact_value(&field.kind)?;
                    }
                    _ => *item = self.try_redact_value(item)?,
                }
            }
        }
        Some(schema)
    }

    pub(crate) fn step_outcome(&self, mut outcome: StepExecOutcome) -> StepExecOutcome {
        // A secret such as "failed" can collide with an enum discriminator.
        // Redact the text directly to keep status and usage intact.
        outcome.summary = self.redact(&outcome.summary);
        for (name, value) in &mut outcome.outputs {
            *value = if factory_secrets::is_secret_field(name) {
                "[secret:internal]".into()
            } else {
                self.redact(value)
            };
        }
        if let Some(model) = outcome.usage.as_mut().and_then(|u| u.model.as_mut()) {
            *model = self.redact(model);
        }
        outcome
    }

    /// Check the complete bounded snapshot, including binary data and
    /// secrets split across consecutive stream chunks.
    pub(crate) fn matches_bytes(&self, bytes: &[u8]) -> bool {
        self.app
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|r| r.matches_bytes(bytes))
            || self
                .handled
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_some_and(|secrets| secrets.redactor().matches_bytes(bytes))
            || self.module_values.redactor().matches_bytes(bytes)
            || lock(&self.sessions)
                .iter()
                .any(|(_, r)| r.matches_bytes(bytes))
    }

    /// Take references only. A blocked step log must never hold a lock
    /// needed to start another session or record a credential.
    pub(crate) fn current(&self) -> Vec<Arc<SecretRedactor>> {
        let mut list = Vec::new();
        list.extend(
            self.app
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        );
        if let Some(values) = self
            .handled
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            list.push(values.redactor());
        }
        list.push(self.module_values.redactor());
        list.extend(lock(&self.sessions).iter().map(|(_, r)| r.clone()));
        list.retain(|r| !r.is_empty());
        list
    }

    pub(crate) fn redact(&self, text: &str) -> String {
        let mut out = match &*self
            .app
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            Some(app) => app.redact(text),
            None => text.to_owned(),
        };
        if let Some(handled) = &*self
            .handled
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            out = handled.redact(&out);
        }
        out = self.module_values.redact(&out);
        for (_, redactor) in lock(&self.sessions).iter() {
            out = redactor.redact(&out);
        }
        out
    }
}

/// Keeps a session's redactor active. Dropping it removes the redactor.
pub(crate) struct RedactorLease {
    redactors: Arc<ActiveRedactors>,
    id: u64,
}

impl Drop for RedactorLease {
    fn drop(&mut self) {
        lock(&self.redactors.sessions).retain(|(id, _)| *id != self.id);
    }
}

/// [`LogService`] for one module.
pub(crate) struct HostLogService {
    target: String,
    redactors: Arc<ActiveRedactors>,
}

impl HostLogService {
    pub(crate) fn new(module_id: &ModuleId, redactors: Arc<ActiveRedactors>) -> Self {
        Self {
            target: log_target(module_id),
            redactors,
        }
    }
}

/// `bruk::module::<module id>`.
pub(crate) fn log_target(module_id: &ModuleId) -> String {
    format!("bruk::module::{module_id}")
}

impl LogService for HostLogService {
    fn agent_startup(&self) -> Box<dyn Send> {
        Box::new(factory_logging::Interval::agent_start(
            self.target.trim_start_matches("bruk::module::"),
        ))
    }

    fn log(&self, level: LogLevel, target: &str, message: &str) {
        let level = match level {
            LogLevel::Error => log::Level::Error,
            LogLevel::Warn => log::Level::Warn,
            LogLevel::Info => log::Level::Info,
            LogLevel::Debug => log::Level::Debug,
            LogLevel::Trace => log::Level::Trace,
        };
        if !log::log_enabled!(target: &self.target, level) {
            return;
        }
        let message = self.redactors.redact(message);
        let part: String = self
            .redactors
            .redact(target)
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
            .take(64)
            .collect();
        if part.is_empty() {
            log::log!(target: &self.target, level, "{message}");
        } else {
            log::log!(target: &self.target, level, "[{part}] {message}");
        }
    }
}

/// Capture only the calling test's synchronous log lines, even under `cargo test`.
#[cfg(test)]
pub(crate) fn capture(target: &'static str, run: impl FnOnce()) -> String {
    use std::{cell::RefCell, sync::Once};

    thread_local! {
        static RECORDS: RefCell<(&'static str, String)> = const { RefCell::new(("", String::new())) };
    }
    struct Capture;
    impl log::Log for Capture {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            RECORDS.with_borrow(|(target, _)| metadata.target() == *target)
        }
        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                RECORDS.with_borrow_mut(|(_, out)| {
                    out.push_str(&record.args().to_string());
                    out.push('\n');
                });
            }
        }
        fn flush(&self) {}
    }
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        log::set_logger(&Capture).expect("another logger is set");
        log::set_max_level(log::LevelFilter::Trace);
    });
    RECORDS.set((target, String::new()));
    run();
    RECORDS.take().1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redactors_cover_live_sessions_and_the_app() {
        let redactors = ActiveRedactors::new();
        let session = Arc::new(SecretRedactor::from_raw_pairs([(
            "LINEAR_API_KEY".to_owned(),
            "lin_api_0123456789".to_owned(),
        )]));
        let lease = redactors.register(session);
        redactors.set_app(Some(Arc::new(SecretRedactor::from_raw_pairs([(
            "internal".to_owned(),
            "ghp_internal_0123456789".to_owned(),
        )]))));

        let line = redactors.redact("key lin_api_0123456789 and ghp_internal_0123456789");
        assert!(!line.contains("lin_api_0123456789"), "{line}");
        assert!(!line.contains("ghp_internal_0123456789"), "{line}");

        drop(lease);
        assert!(
            redactors
                .redact("lin_api_0123456789")
                .contains("lin_api_0123456789"),
            "an ended session's redactor stays active"
        );
    }

    #[test]
    fn redactors_cover_the_app_secrets_bruk_reads_as_it_reads_them() {
        let redactors = ActiveRedactors::new();
        let handled = HandledSecrets::new();
        redactors.set_handled(Some(Arc::clone(&handled)));
        assert_eq!(
            redactors.redact("sk-app-0123456789"),
            "sk-app-0123456789",
            "nothing read yet"
        );

        handled.add(
            "DEPLOY_TOKEN",
            &secrecy::SecretString::from("sk-app-0123456789".to_owned()),
        );
        assert_eq!(
            redactors.redact("deploying with sk-app-0123456789"),
            "deploying with [secret:DEPLOY_TOKEN]"
        );

        redactors.set_handled(None);
        assert!(redactors.redact("sk-app-0123456789").contains("sk-app"));
    }

    #[test]
    fn targets_name_the_module() {
        assert_eq!(
            log_target(&ModuleId::from_static("bruk.codex")),
            "bruk::module::bruk.codex"
        );
    }
}

#[test]
fn structured_credentials_are_masked_before_the_first_read() {
    let redactors = ActiveRedactors::new();
    let event = serde_json::json!({
        "github_token":"embedded-t",
        "slots":[{"password":"d"},{"secret_value":42}],
        "state":{"type":[{"kind":{"token":"q"}}]},
        "item":"action",
        "private_input":"d",
        "input_tokens":1
    });
    let safe = redactors.try_redact_value(&event).unwrap();
    assert_eq!(safe["github_token"], "[secret:internal]");
    assert_eq!(safe["slots"][0]["password"], "[secret:internal]");
    assert_eq!(safe["slots"][1]["secret_value"], "[secret:internal]");
    assert_eq!(
        safe["state"]["type"][0]["kind"]["token"],
        "[secret:internal]"
    );
    assert_eq!(safe["private_input"], "[secret:internal]");
    assert_eq!(safe["input_tokens"], 1);
}

#[test]
fn a_secret_matching_a_status_cannot_bypass_step_redaction() {
    let redactors = ActiveRedactors::new();
    redactors
        .module_values
        .add("picked", &"failed".to_owned().into());
    let safe = redactors.step_outcome(
        StepExecOutcome::failed("reason=failed")
            .with_output("state", "failed")
            .with_output("token", "x"),
    );
    assert!(!safe.is_success());
    assert!(!safe.summary.contains("failed"));
    assert!(!safe.outputs["state"].contains("failed"));
    assert_eq!(safe.outputs["token"], "[secret:internal]");
}
