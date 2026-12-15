//! File references travel as opaque IDs. Only the machine's completed
//! visits and declared composite ports can authorize an ID for dispatch.
use super::*;
use crate::{artifact::Input, journal::Store};
use factory_workflows::artifacts::FileSpec;
use std::sync::Arc;

const INVALID: &str = "Invalid artifact reference";
const MISSING: &str = "Required artifact input is missing";

impl Execution {
    /// Simulators do not open run files. A real host also verifies bytes
    /// when crossing a composite boundary, before any child work starts.
    pub fn bind_artifact_store(&mut self, store: Arc<dyn Store>) {
        self.artifact_store = Some(store);
    }

    /// The caller selects only a pending attempt and a declared port. Get
    /// the binding, contract and profile from the execution itself.
    pub fn read_input(&self, id: &WorkId, name: &str) -> Result<Option<Vec<u8>>, &'static str> {
        let frame = self.owner(id).map_err(|_| INVALID)?;
        let work = self
            .pending
            .iter()
            .find(|work| &work.id == id)
            .ok_or(INVALID)?;
        let files = self
            .registry
            .resolve(&work.src)
            .map_err(|_| INVALID)?
            .artifacts(&work.input)
            .map_err(|_| INVALID)?
            .ok_or(INVALID)?;
        let spec = files.inputs.get(name).ok_or(INVALID)?;
        let Some(version) = work.input["artifact_versions"][name].as_str() else {
            return if spec.required {
                Err(MISSING)
            } else {
                Ok(None)
            };
        };
        let reference = self.reference(&frame, id, spec, version)?;
        let store = self
            .artifact_store
            .as_deref()
            .ok_or("Local artifact storage is unavailable")?;
        checked(store, reference, spec)
    }

    fn reference<'a>(
        &'a self,
        frame: &NodePath,
        work: &'a WorkId,
        spec: &'a FileSpec,
        version: &'a str,
    ) -> Result<Input<'a>, &'static str> {
        let run = self.frame(frame).ok_or(INVALID)?;
        let start = match self.children.get(frame) {
            Some(child) => *self.outstanding.get(&child.invocation.id).ok_or(INVALID)?,
            None => 0,
        };
        let (producer, name) = if let Some((id, output)) = spec.source() {
            let path = run.invocation_path(&id).ok_or(INVALID)?;
            // An explicit version may select an older result, but only
            // within this instance of the declaring machine.
            let source = self.history[start..]
                .iter()
                .rev()
                .find(|visit| {
                    &visit.work.id.path == path
                        && matches!(&visit.result, VisitResult::Completed(result)
                        if result["artifacts"][&output].as_str() == Some(version))
                })
                .ok_or(INVALID)?;
            let desc = self
                .registry
                .resolve(&source.work.src)
                .map_err(|_| INVALID)?;
            if matches!(desc.operation, Operation::Composite(_)) {
                self.original(version)?
            } else {
                // A direct producer cannot alias another attempt's file
                // or a differently named output by returning the same ID.
                (&source.work.id, output)
            }
        } else {
            let name = spec.input_source().ok_or(INVALID)?;
            let child = self.children.get(frame).ok_or(INVALID)?;
            if child.invocation.input["artifact_versions"][&name].as_str() != Some(version)
                || run.context()["inputs"]["artifacts"][&name].as_str() != Some(version)
            {
                return Err(INVALID);
            }
            self.original(version)?
        };
        Ok(Input {
            work,
            version,
            producer,
            name,
            media_type: &spec.media_type,
            max_bytes: spec.max_bytes,
        })
    }

    fn original(&self, version: &str) -> Result<(&WorkId, String), &'static str> {
        // The public name can change at every boundary. Recover the
        // original producing attempt, not a child or caller's alias.
        for visit in self.history.iter().rev() {
            let VisitResult::Completed(result) = &visit.result else {
                continue;
            };
            let Some(files) = result["artifacts"].as_object() else {
                continue;
            };
            let Some((name, _)) = files.iter().find(|(_, id)| id.as_str() == Some(version)) else {
                continue;
            };
            let desc = self
                .registry
                .resolve(&visit.work.src)
                .map_err(|_| INVALID)?;
            if matches!(desc.operation, Operation::Composite(_)) {
                continue;
            }
            if desc
                .artifacts(&visit.work.input)
                .map_err(|_| INVALID)?
                .is_some_and(|decl| decl.outputs.contains_key(name))
            {
                return Ok((&visit.work.id, name.clone()));
            }
        }
        Err(INVALID)
    }

    pub(super) fn child_input(
        &self,
        frame: &NodePath,
        work: &Work,
        desc: &Descriptor,
        restored: Option<&Value>,
    ) -> Result<Value, &'static str> {
        let mut args = work.input.clone();
        let Some(interface) = &desc.composite_artifacts else {
            return desc.bind(args).map_err(|_| INVALID);
        };
        args.as_object_mut()
            .ok_or(INVALID)?
            .remove("artifact_versions");
        let call = desc.artifacts(&args).map_err(|_| INVALID)?.ok_or(INVALID)?;
        args["artifacts"] = json!({});
        for (name, port) in &interface.inputs {
            let binding = call.inputs.get(name);
            let Some(version) = work.input["artifact_versions"][name].as_str() else {
                if port.required || binding.is_some_and(|file| file.required) {
                    return Err(MISSING);
                }
                continue;
            };
            let spec = binding.ok_or(INVALID)?;
            // A version can be known while its optional file was already
            // absent at entry. Preserve that absence on a resume.
            if !port.required
                && !spec.required
                && restored.is_some_and(|args| args["artifacts"].get(name).is_none())
            {
                continue;
            }
            let reference = self.reference(frame, &work.id, spec, version)?;
            if let Some(store) = &self.artifact_store {
                let Some(bytes) = checked(store.as_ref(), reference, spec)? else {
                    if port.required {
                        return Err(MISSING);
                    }
                    continue;
                };
                port.validate_bytes(&bytes)?;
            }
            args["artifacts"][name] = json!(version);
        }
        Ok(args)
    }

    pub(super) fn child_outputs(
        &self,
        child: &Child,
        desc: &Descriptor,
        published: &mut Value,
    ) -> Result<(), &'static str> {
        let Some(interface) = &desc.composite_artifacts else {
            return Ok(());
        };
        let id = &child.invocation.id;
        for (name, spec) in &interface.outputs {
            let Some(version) = spec.select(child.run.context()) else {
                if spec.required {
                    return Err("Required child artifact is missing");
                }
                continue;
            };
            let reference = self.reference(&id.path, id, spec, version)?;
            if let Some(store) = &self.artifact_store
                && checked(store.as_ref(), reference, spec)?.is_none()
            {
                continue;
            }
            published["artifacts"][name] = json!(version);
        }
        Ok(())
    }
}

fn checked(
    store: &dyn Store,
    reference: Input<'_>,
    spec: &FileSpec,
) -> Result<Option<Vec<u8>>, &'static str> {
    let bytes = store.artifact_input(reference)?;
    if let Some(bytes) = &bytes {
        spec.validate_bytes(bytes)?;
    } else if spec.required {
        return Err(MISSING);
    }
    Ok(bytes)
}
