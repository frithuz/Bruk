//! Keep a gesture in a Bruk picker distinct from the ordinary settings map.
//! Modules can write that map themselves, and a workflow can arrive from Git.

use std::sync::{Arc, Weak};

use factory_module_api::{
    ModuleId,
    services::SettingsScope,
    settings::{FieldKind, FieldProblem, SettingsMap, SettingsSchema},
};
use factory_modules::{HostError, ModuleHost};
use serde_json::Value;

/// One field edited in a host-rendered form. Only the secret combobox emits `Pick`.
pub enum SettingChange {
    Value(Option<Value>),
    Pick(Option<String>),
}

impl SettingChange {
    /// Check both ends of the callback. A refreshed schema must never turn a text
    /// field or a module's own list of choices into a credential picker.
    pub(crate) fn apply(
        self,
        schema: &SettingsSchema,
        field: &str,
        values: &mut SettingsMap,
    ) -> Result<Option<Pick>, Vec<FieldProblem>> {
        let Some(definition) = schema.field(field).filter(|definition| {
            definition
                .visible_when
                .as_ref()
                .is_none_or(|condition| condition.matches(&schema.resolve(values)))
        }) else {
            return Err(vec![FieldProblem::new(
                field,
                "is no longer available. Reopen the form.",
            )]);
        };
        let (value, pick) = match (self, &definition.kind) {
            (Self::Pick(reference), FieldKind::SecretPicker { .. }) => {
                if let Some(id) = &reference
                    && !crate::secrets::secrets()
                        .with_untracked(|s| s.secrets.iter().any(|r| r.id == *id && pickable(r)))
                {
                    return Err(vec![FieldProblem::new(
                        field,
                        "needs a new pick from Bruk’s secrets.",
                    )]);
                }
                let value = reference.clone().map(Value::String);
                (
                    value,
                    Some(Pick {
                        field: field.to_owned(),
                        reference,
                    }),
                )
            }
            (Self::Pick(_), _) | (_, FieldKind::SecretPicker { .. }) => {
                return Err(vec![FieldProblem::new(
                    field,
                    "changed. Reopen the form and choose again.",
                )]);
            }
            (Self::Value(value), _) => (value, None),
        };
        match value {
            Some(value) => values.insert(field.to_owned(), value),
            None => values.remove(field),
        };
        let problems: Vec<_> = schema
            .check_values(values)
            .into_iter()
            .filter(|problem| problem.field == field)
            .collect();
        if problems.is_empty() {
            Ok(pick)
        } else {
            Err(problems)
        }
    }
}

pub(crate) fn pickable(record: &factory_secrets::SecretRecord) -> bool {
    record.is_pickable() && record.project_id().is_none()
}

/// Only constructed after checking the actual picker field and Bruk's metadata.
pub(crate) struct Pick {
    field: String,
    reference: Option<String>,
}

impl Pick {
    pub(crate) fn for_module(
        self,
        host: &Arc<ModuleHost>,
        module: ModuleId,
        scope: SettingsScope,
        page: &str,
    ) -> PickerEdit {
        PickerEdit {
            host: Arc::downgrade(host),
            module,
            scope,
            // Delimit the escaped field so clearing key leaves key_backup alone.
            slot: format!("{}/", factory_workflows::chart::child(page, &self.field)),
            field: self.field,
            reference: self.reference,
        }
    }
}

/// Capture the owner, project and profile at the gesture, even if another
/// worker ends up writing the newest values for a coalesced save.
#[derive(Clone)]
pub(crate) struct PickerEdit {
    host: Weak<ModuleHost>,
    module: ModuleId,
    scope: SettingsScope,
    slot: String,
    pub(crate) field: String,
    reference: Option<String>,
}

impl PickerEdit {
    pub(crate) fn matches(&self, value: Option<&Value>) -> bool {
        match (&self.reference, value) {
            (Some(id), Some(Value::String(actual))) => id == actual,
            (None, None) => true,
            _ => false,
        }
    }

    pub(crate) fn save(&self, host: &Arc<ModuleHost>) -> Result<(), HostError> {
        if !self.host.ptr_eq(&Arc::downgrade(host)) {
            return Err(HostError::ShutDown);
        }
        host.set_picked_secret(
            &self.module,
            self.scope,
            &self.slot,
            self.reference.as_deref(),
        )
    }
}

/// Writes without a pending settings map. A workflow edit has already been
/// saved to disk by the time its picker changes are committed.
pub(crate) enum PickWrite {
    Edit(PickerEdit),
    Clear {
        module: ModuleId,
        project: u64,
        prefix: String,
    },
}

impl PickWrite {
    pub(crate) fn save(&self, host: &Arc<ModuleHost>) -> Result<(), HostError> {
        match self {
            Self::Edit(edit) => edit.save(host),
            Self::Clear {
                module,
                project,
                prefix,
            } => host.clear_picked_secrets(module, SettingsScope::Project(*project), prefix),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{host::SettingsSaves, secrets::secrets};
    use factory_module_api::{
        issues::IssueProject,
        services::SettingsScope::{Global, Project},
        settings::{Field, FieldCondition, SettingsSection},
    };
    use factory_modules::{
        MemorySettings, ModuleHostConfig, SettingsBackend, offline_builtin_modules,
    };
    use factory_secrets::{
        CredentialKind, EnvScope, Exposure, InternalPurpose, SecretKind, SecretRecord,
    };
    use nsh_core::element::Runtime;
    use serde_json::json;

    fn credential(name: &str) -> String {
        let record = SecretRecord::new_keychain(
            name,
            SecretKind::Internal {
                purpose: InternalPurpose::Credential {
                    credential: CredentialKind::GitHubToken,
                },
            },
            0,
        );
        let id = record.id.clone();
        secrets().update(|s| s.secrets.push(record));
        id
    }

    fn schema() -> SettingsSchema {
        SettingsSchema::new().with_section(
            SettingsSection::new("account", "Account")
                .with_item(Field::new("key", "Key", FieldKind::secret_picker()))
                .with_item(Field::new("other", "Other", FieldKind::secret_picker()))
                .with_item(Field::new("name", "Name", FieldKind::text()))
                .with_item(
                    Field::new("conditional", "Conditional", FieldKind::secret_picker())
                        .with_visible_when(FieldCondition::is_set("name")),
                ),
        )
    }

    #[test]
    fn a_pick_requires_a_visible_picker_and_one_of_its_actual_options() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let id = credential("Work");
        let project = SecretRecord::new_keychain(
            "LOCAL",
            SecretKind::Env {
                scope: EnvScope::Project(7),
                exposure: Exposure::AgentAndSteps,
            },
            0,
        );
        let sealed = SecretRecord::new_keychain(
            "Manager",
            SecretKind::Internal {
                purpose: InternalPurpose::ManagerAuth {
                    manager: "bws".into(),
                },
            },
            0,
        );
        secrets().update(|s| s.secrets.extend([project.clone(), sealed.clone()]));
        let mut values = SettingsMap::new();
        let apply = |field: &str, change: SettingChange, values: &mut SettingsMap| {
            change.apply(&schema(), field, values)
        };
        for (field, change) in [
            ("key", SettingChange::Value(Some(json!(id)))),
            ("name", SettingChange::Pick(Some(id.clone()))),
            ("conditional", SettingChange::Pick(Some(id.clone()))),
            ("key", SettingChange::Pick(Some("missing".into()))),
            ("key", SettingChange::Pick(Some(project.id))),
            ("key", SettingChange::Pick(Some(sealed.id))),
        ] {
            assert!(apply(field, change, &mut values).is_err());
            assert!(values.is_empty());
        }
        assert!(
            apply("key", SettingChange::Pick(Some(id)), &mut values)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn coalesced_saves_keep_only_explicit_picks_and_respect_rejection_and_clear() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let first = credential("First");
        let second = credential("Second");
        let settings = Arc::new(MemorySettings::new());
        let home = tempfile::tempdir().unwrap();
        let host = Arc::new(ModuleHost::start(
            ModuleHostConfig::new(home.path()).with_settings(settings.clone()),
            offline_builtin_modules(),
        ));
        let owner = ModuleId::from_static("bruk.openrouter");
        let permits = |id: &str| settings.permits_secret(&owner, Global, id).unwrap();
        let queue = SettingsSaves::default();
        let mut values = SettingsMap::from([("other".into(), json!(second))]);
        let enqueue = |values: &mut SettingsMap, name, change: SettingChange| {
            let pick = change.apply(&schema(), name, values).unwrap();
            queue.queue(
                "pane",
                values.clone(),
                pick.map(|p| p.for_module(&host, owner.clone(), Global, "settings")),
            );
        };
        let save = || {
            queue
                .save_newest(&"pane", |pending| {
                    pending.save(&host, |values| {
                        settings.save(&owner, Global, values).map_err(Into::into)
                    })
                })
                .unwrap()
        };
        enqueue(&mut values, "key", SettingChange::Pick(Some(first.clone())));
        enqueue(
            &mut values,
            "name",
            SettingChange::Value(Some(json!("Work"))),
        );
        save();
        assert!(permits(&first));
        assert!(!permits(&second), "the other id came from a module");
        enqueue(
            &mut values,
            "key",
            SettingChange::Pick(Some(second.clone())),
        );
        assert!(
            queue
                .save_newest(&"pane", |pending| pending
                    .save(&host, |_| Err(HostError::InvalidSettings(Vec::new()))))
                .is_err()
        );
        assert!(permits(&first) && !permits(&second));
        enqueue(
            &mut values,
            "key",
            SettingChange::Pick(Some(second.clone())),
        );
        save();
        assert!(!permits(&first) && permits(&second));
        enqueue(&mut values, "key", SettingChange::Pick(None));
        save();
        assert!(!permits(&second));
        enqueue(&mut values, "key", SettingChange::Pick(Some(first.clone())));
        values.insert("key".into(), json!(second));
        enqueue(&mut values, "name", SettingChange::Value(None));
        save();
        assert!(!permits(&first) && !permits(&second));
    }

    #[test]
    fn legacy_github_id_needs_a_repick_and_disconnect_revokes_only_that_project() {
        use factory_module_github::{MODULE_ID, SOURCE_ID};
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let id = credential("My GitHub");
        let settings = Arc::new(MemorySettings::new());
        let home = tempfile::tempdir().unwrap();
        let host = Arc::new(ModuleHost::start(
            ModuleHostConfig::new(home.path()).with_settings(settings.clone()),
            offline_builtin_modules(),
        ));
        let module = ModuleId::from_static(MODULE_ID);
        let permits = |scope| settings.permits_secret(&module, scope, &id).unwrap();
        let project = IssueProject::new(7, "test", home.path());
        let values = SettingsMap::from([
            ("token".to_owned(), json!(id)),
            ("sign_in".to_owned(), json!("personal_token")),
            ("repository".to_owned(), json!("acme/api")),
        ]);
        crate::issue_sources::move_github_settings(&host, vec![(7, values.clone())]);
        let mut stored = host.issue_source_settings(SOURCE_ID, 7).unwrap();
        assert_eq!(stored, values);
        assert!(!permits(Project(7)));
        let schema = host
            .issue_source_settings_schema(SOURCE_ID, &project)
            .unwrap();
        let pick = SettingChange::Pick(Some(id.clone()))
            .apply(&schema, "token", &mut stored)
            .unwrap()
            .unwrap();
        let queue = SettingsSaves::default();
        queue.queue(
            "source",
            stored,
            Some(pick.for_module(&host, module.clone(), Project(7), "issues/github")),
        );
        queue
            .save_newest(&"source", |pending| {
                pending.save(&host, |values| {
                    host.save_issue_source_settings(SOURCE_ID, &project, values)
                })
            })
            .unwrap();
        assert!(permits(Project(7)) && !permits(Project(8)) && !permits(Global));
        host.set_picked_secret(&module, Project(8), "issues/github/token", Some(&id))
            .unwrap();
        queue.queue_writes(
            "source",
            vec![PickWrite::Clear {
                module: module.clone(),
                project: 7,
                prefix: "issues/github/".into(),
            }],
        );
        queue
            .save_newest(&"source", |pending| {
                pending.save(&host, |_| panic!("no settings to write"))
            })
            .unwrap();
        assert!(!permits(Project(7)) && permits(Project(8)));
    }
}
