//! Save only deliberate choices that survive editing, undo and validation.
//! Workflow source is untrusted. It can revoke a choice, never create one.
use std::{collections::BTreeMap, sync::Arc};

use factory_module_api::{ModuleId, services::SettingsScope};
use factory_modules::HostState;
use factory_workflows::{
    chart::child,
    registry::{Kind, sites},
};
use nsh_core::prelude::*;
use serde_json::Value;

use super::{core, key, update};
use crate::{
    host::{SettingsSaves, module_host_slot},
    jobs::run_in_background,
    secret_picks::{PickWrite, PickerEdit, SettingChange},
    shell::shell,
};

type Step = (String, String);
type Inputs = BTreeMap<Step, Value>;

#[derive(Clone, Default)]
pub(super) struct Picks {
    saved: Inputs,
    pending: BTreeMap<(Step, String), PickerEdit>,
}

fn inputs(machine: &Value) -> Inputs {
    sites(machine)
        .into_iter()
        .filter_map(|site| {
            if site.kind != Kind::Invoke {
                return None;
            }
            let src = site.value["src"].as_str()?.strip_prefix("module/")?;
            let id = site.value["id"].as_str()?;
            Some(((src.to_owned(), id.to_owned()), site.value["input"].clone()))
        })
        .collect()
}

fn prefix(workflow: &str) -> String {
    format!("{}/", child("workflow", workflow))
}

fn step_page(workflow: &str, step: &str) -> String {
    child(&child("workflow", workflow), step)
}

impl Picks {
    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(super) fn open(machine: &Value) -> Self {
        Self {
            saved: inputs(machine),
            ..Self::default()
        }
    }

    pub(super) fn saved(&mut self, machine: &Value, project: u64, workflow: &str) {
        let current = inputs(machine);
        let writes = self.reconcile(current, project, workflow);
        queue(project, workflow, writes);
    }

    fn reconcile(&mut self, current: Inputs, project: u64, workflow: &str) -> Vec<PickWrite> {
        let mut writes = vec![];
        for (step @ (src, id), old) in &self.saved {
            let Some(module) = src
                .split_once('/')
                .and_then(|(owner, _)| ModuleId::new(owner).ok())
            else {
                continue;
            };
            let Some(new) = current.get(step) else {
                writes.push(PickWrite::Clear {
                    module,
                    project,
                    prefix: format!("{}/", step_page(workflow, id)),
                });
                continue;
            };
            if let Some(fields) = old.as_object() {
                for (field, value) in fields {
                    if new.get(field) != Some(value) {
                        writes.push(PickWrite::Clear {
                            module: module.clone(),
                            project,
                            prefix: format!("{}/", child(&step_page(workflow, id), field)),
                        });
                    }
                }
            }
        }
        for ((step, field), edit) in std::mem::take(&mut self.pending) {
            if let Some(args) = current.get(&step)
                && edit.matches(args.get(&field))
            {
                writes.push(PickWrite::Edit(edit));
            }
        }
        self.saved = current;
        writes
    }
}

/// Handle the inspector callback against the current step, including a
/// possible source change while the picker was open.
pub fn change_module_input(pointer: &str, src: &str, id: &str, field: &str, change: SettingChange) {
    super::close_workflow_editor_run_form();
    let key = key();
    let project = core().with_untracked(|c| c.project_id_by_name(&key.0));
    update(|session| {
        if !super::commit(session, &key) {
            return;
        }
        let editor = &mut session.editor;
        let Some(site) = sites(editor.document().machine()).into_iter().find(|site| {
            site.kind == Kind::Invoke
                && site.pointer == pointer
                && site.value["id"] == id
                && site.value["src"] == src
        }) else {
            return;
        };
        let Some(uses) = src.strip_prefix("module/") else {
            return;
        };
        let Some(info) = crate::module_step_type(uses) else {
            return;
        };
        let mut args = site.value["input"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect();
        let Ok(pick) = change.apply(&info.schema, field, &mut args) else {
            session.message =
                Some("The field or choice changed. Open the inspector and choose again.".into());
            return;
        };
        let pending = if let Some(pick) = pick {
            let (Some(project), HostState::Ready(host)) = (project, module_host_slot().state())
            else {
                session.message = Some(
                    "Open the project and wait for modules to load before picking a credential."
                        .into(),
                );
                return;
            };
            Some(pick.for_module(
                &host,
                info.module_id,
                SettingsScope::Project(project),
                &step_page(&key.1, id),
            ))
        } else {
            None
        };
        let at = child(&child(pointer, "input"), field);
        let result = match args.remove(field) {
            Some(value) => editor.set(&at, value),
            None if editor.document().authored().pointer(&at).is_some() => editor.delete(&at),
            None => Ok(()),
        };
        if let Err(error) = result {
            session.message = Some(error.to_string());
            return;
        }
        session.message = None;
        if let Some(edit) = pending {
            session
                .picks
                .pending
                .insert(((uses.to_owned(), id.to_owned()), field.to_owned()), edit);
            session.message = Some("Save the workflow to apply this credential choice.".into());
        }
        session.refresh();
    });
}

#[derive(Clone, Default)]
struct Saves(Arc<SettingsSaves<(u64, String)>>);

fn queue(project: u64, workflow: &str, writes: Vec<PickWrite>) {
    if writes.is_empty() {
        return;
    }
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let saves = global::<Saves>().with_untracked(|s| s.0.clone());
    let key = (project, workflow.to_owned());
    saves.queue_writes(key.clone(), writes);
    let owner = Arc::downgrade(&host);
    run_in_background(
        "saving workflow credential selections",
        move || saves.save_newest(&key, |pending| pending.save(&host, |_| Ok(()))),
        move |answer| {
            if !matches!(answer, Ok(Ok(())))
                && owner
                    .upgrade()
                    .as_ref()
                    .is_some_and(crate::host::is_current_host)
            {
                shell().update(|s| {
                    s.status_message=Some(
                        "Bruk couldn't update the credential selection. Open the workflow and pick again.".into(),
                    );
                });
            }
        },
    );
}

pub(crate) fn deleted(project: u64, workflow: &str) {
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let writes = host
        .modules()
        .into_iter()
        .map(|manifest| PickWrite::Clear {
            module: manifest.id,
            project,
            prefix: prefix(workflow),
        })
        .collect();
    queue(project, workflow, writes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_modules::{
        MemorySettings, ModuleHost, ModuleHostConfig, SettingsBackend, offline_builtin_modules,
    };
    use factory_secrets::{CredentialKind, InternalPurpose, SecretKind, SecretRecord};
    use nsh_core::element::Runtime;
    use serde_json::json;

    #[test]
    fn only_the_saved_picker_gesture_can_authorize_a_workflow_input() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = tempfile::tempdir().unwrap();
        let settings = Arc::new(MemorySettings::new());
        let host = Arc::new(ModuleHost::start(
            ModuleHostConfig::new(temp.path()).with_settings(settings.clone()),
            offline_builtin_modules(),
        ));
        let record = SecretRecord::new_keychain(
            "Testing",
            SecretKind::Internal {
                purpose: InternalPurpose::Credential {
                    credential: CredentialKind::ApiKey,
                },
            },
            0,
        );
        let reference = record.id.clone();
        crate::secrets::secrets().update(|s| s.secrets.push(record));
        let src = "bruk.openrouter/model_call";
        let info = host.step_type(src).unwrap();
        let field = &info
            .schema
            .fields()
            .find(|f| {
                matches!(
                    f.kind,
                    factory_module_api::settings::FieldKind::SecretPicker { .. }
                )
            })
            .unwrap()
            .id;
        let project = 42;
        let scope = SettingsScope::Project(project);
        let allowed = |id: &str| settings.permits_secret(&info.module_id, scope, id).unwrap();
        let workflow = "local/test";
        let machine = |value: &str| json!({"invoke":{"id":"ask","src":format!("module/{src}"),"input":{(field):value}}});
        let mut picks = Picks::open(&machine("copied"));
        let stage = |picks: &mut Picks| {
            let pick = SettingChange::Pick(Some(reference.clone()))
                .apply(&info.schema, field, &mut Default::default())
                .unwrap()
                .unwrap();
            let edit = pick.for_module(
                &host,
                info.module_id.clone(),
                scope,
                &step_page(workflow, "ask"),
            );
            picks
                .pending
                .insert(((src.into(), "ask".into()), field.clone()), edit);
        };
        let save = |picks: &mut Picks, doc: &Value| {
            for write in picks.reconcile(inputs(doc), project, workflow) {
                write.save(&host).unwrap();
            }
        };
        save(&mut picks, &machine(&reference));
        assert!(!allowed(&reference));
        stage(&mut picks);
        save(&mut picks, &machine("from-source"));
        assert!(!allowed(&reference));
        assert!(!allowed("from-source"));
        stage(&mut picks);
        save(&mut picks, &machine(&reference));
        assert!(allowed(&reference));
        assert!(
            !settings
                .permits_secret(&info.module_id, SettingsScope::Project(43), &reference)
                .unwrap()
        );
        save(&mut picks, &machine("overwritten"));
        assert!(!allowed(&reference));
        assert!(!allowed("overwritten"));
        stage(&mut picks);
        save(&mut picks, &machine(&reference));
        assert!(allowed(&reference));
        save(&mut picks, &json!({}));
        assert!(!allowed(&reference));
        assert!(!step_page(workflow, "ask").starts_with(&prefix("local")));
    }
}
