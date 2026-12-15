//! File references travel as opaque IDs. Only the machine's completed
//! visits and declared composite ports can authorize an ID for dispatch.
use super::*;
use crate::{artifact::Input, journal::Store};
use factory_workflows::artifacts::FileSpec;
use std::sync::Arc;

const INVALID: &str = "Invalid artifact reference";
const MISSING: &str = "Required artifact input is missing";

/// The invocation path names the composite sites. The parent token and
/// lane visits distinguish calls to those sites across loops and retries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactVisit {
    pub parent_attempt: Option<String>,
    pub lanes: Vec<Lane>,
    pub group: Option<String>,
    /// Pinned candidates are in the pending work. Only verified inputs
    /// actually supplied to this attempt appear here.
    pub inputs: Option<BTreeMap<String, String>>,
}

pub(super) fn versions(value: &Value) -> BTreeMap<String, String> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, id)| Some((name.clone(), id.as_str()?.to_owned())))
        .collect()
}

impl Execution {
    pub(super) fn artifact_visit(
        &self,
        frame: &NodePath,
        work: &Work,
        desc: &Descriptor,
    ) -> Result<Option<ArtifactVisit>, String> {
        let Some(files) = desc.artifacts(&work.input)? else {
            return Ok(None);
        };
        Ok(Some(ArtifactVisit {
            parent_attempt: self
                .children
                .get(frame)
                .map(|child| child.invocation.id.attempt.clone()),
            lanes: self.lanes_in_frame(&work.id, frame.clone(), |_| false)?,
            group: files.group,
            inputs: None,
        }))
    }

    /// Called immediately before committing dispatch, after the runner has
    /// copied each available input into its private directory.
    pub fn supplied_artifacts(&mut self, id: &WorkId, supplied: &[String]) -> Result<(), String> {
        let index = *self.outstanding.get(id).ok_or(INVALID)?;
        let visit = &mut self.history[index];
        if let Some(files) = &mut visit.artifacts {
            let mut inputs = versions(&visit.work.input["artifact_versions"]);
            inputs.retain(|name, _| supplied.contains(name));
            if inputs.len() != supplied.len()
                || files.inputs.as_ref().is_some_and(|prior| *prior != inputs)
            {
                return Err(INVALID.into());
            }
            files.inputs = Some(inputs);
        }
        Ok(())
    }

    /// Simulators do not open run files. A real host also verifies bytes
    /// when crossing a composite boundary, before any child work starts.
    pub fn bind_artifact_store(&mut self, store: Arc<dyn Store>) {
        self.artifact_store = Some(store);
    }

    /// Before consuming a buffered result or verified provider receipt, check
    /// that this exact worker supplied every required local output. Never
    /// infer a successful completion from a file left by an interrupted write.
    pub fn replay_result(
        &self,
        id: WorkId,
        result: Result<Value, Value>,
        store: &dyn Store,
    ) -> Event {
        let output = match result {
            Ok(output) => output,
            Err(error) => return Event::Failed(id, error),
        };
        match self.verify_outputs(&id, &output, store) {
            Ok(()) => Event::Completed(id, output),
            Err(message) => Event::Failed(id, json!({"code":"artifact_output","message":message})),
        }
    }

    fn verify_outputs(
        &self,
        id: &WorkId,
        output: &Value,
        store: &dyn Store,
    ) -> Result<(), &'static str> {
        let desc = self.descriptor(id).map_err(|_| INVALID)?;
        let work = &self.history[self.outstanding[id]].work;
        let Some(files) = desc.artifacts(&work.input).map_err(|_| INVALID)? else {
            return Ok(());
        };
        if let Some(reference) = work.review_id() {
            if output["review_id"] != reference {
                return Err(INVALID);
            }
            for (name, spec) in &files.inputs {
                if spec.required {
                    self.read_input(id, name)?.ok_or(MISSING)?;
                }
            }
        }
        for (name, spec) in files.outputs {
            let Some(version) = output["artifacts"][&name].as_str() else {
                if spec.required {
                    return Err("Required artifact output is missing");
                }
                continue;
            };
            let reference = Input {
                work: id,
                producer: id,
                version,
                name,
                media_type: &spec.media_type,
                max_bytes: spec.max_bytes,
            };
            checked(store, reference, &spec).map_err(|message| match message {
                MISSING => "Required artifact output is missing",
                other => other,
            })?;
        }
        Ok(())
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
        let prior = self.history[self.outstanding[id]]
            .artifacts
            .as_ref()
            .and_then(|visit| visit.inputs.as_ref());
        if let Some(inputs) = prior {
            // An optional input can be absent on the original dispatch.
            // Once supplied, it is part of this attempt's exact input set.
            match inputs.get(name) {
                None if !spec.required => return Ok(None),
                Some(pin) if work.input["artifact_versions"][name] == *pin => {}
                _ => return Err(INVALID),
            }
        }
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
        let bytes = checked(store, reference, spec)?;
        if prior.is_some() && bytes.is_none() {
            return Err("Previously supplied artifact input is missing");
        }
        Ok(bytes)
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

    /// Recheck a bound version against a declared producing visit in this
    /// run. The scoped binding separately checks visibility at the event.
    pub fn produced_version(&self, version: &str) -> bool {
        self.original(version).is_ok()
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
