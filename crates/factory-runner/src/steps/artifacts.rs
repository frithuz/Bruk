//! Separate private input and output areas for each invocation. Only
//! explicitly bound, verified copies enter the input directory.
use super::{StepEnv, StepInput};
use crate::RunnerError;
use factory_types::ChildCommand;
use factory_workflow_runtime::{
    artifact::{Capture, Directory, Input},
    audit::Observation,
    journal::Store,
};
use factory_workflows::{
    artifacts::{Artifacts, FileSpec},
    machine::Work,
};
use std::{collections::BTreeMap, io::Write};
use tempfile::TempDir;

fn area(prefix: &str) -> Result<(TempDir, Directory), &'static str> {
    let unavailable = |_| "Cannot prepare private artifact directory";
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let temporary = builder.tempdir().map_err(unavailable)?;
    let directory = Directory::open(temporary.path()).map_err(unavailable)?;
    Ok((temporary, directory))
}

/// Run before journal dispatch or starting an executor. The chart has
/// already bound the version IDs from this invocation's visible scope.
pub(crate) fn inputs(store: &dyn Store, work: &Work) -> Result<Option<TempDir>, &'static str> {
    if work.src != "bruk.shell" || work.input.get("artifacts").is_none() {
        return Ok(None);
    }
    let files =
        Artifacts::parse(&work.input["artifacts"]).map_err(|_| "Invalid artifact declarations")?;
    if files.inputs.is_empty() {
        return Ok(None);
    }
    let (temporary, directory) = area("bruk-input-")?;
    for (name, spec) in &files.inputs {
        let (source, output) = spec.source().ok_or("Invalid artifact source")?;
        let bytes = match work.input["artifact_versions"][name].as_str() {
            Some(version) => store.artifact_input(Input {
                work: &work.id,
                version,
                source: &source,
                name: &output,
                media_type: &spec.media_type,
                max_bytes: spec.max_bytes,
            })?,
            None => None,
        };
        let Some(bytes) = bytes else {
            if spec.required {
                return Err("Required artifact input is missing");
            }
            continue;
        };
        spec.validate_bytes(&bytes)?;
        directory
            .create(&spec.path)
            .and_then(|mut file| file.write_all(&bytes))
            .map_err(|_| "Cannot prepare artifact input")?;
    }
    Ok(Some(temporary))
}

pub(super) fn expose(
    env: &mut StepEnv<'_>,
    command: ChildCommand,
    key: &str,
    area: &TempDir,
) -> ChildCommand {
    let path = area.path();
    env.redactor = env
        .redactor
        .with_raw_pairs([(key.into(), path.to_string_lossy().into_owned())]);
    command.env(key, path)
}

pub(super) struct OutputArea<'a> {
    outputs: &'a BTreeMap<String, FileSpec>,
    temporary: TempDir,
    directory: Directory,
    revision: Option<String>,
    snapshot: Option<String>,
}

impl<'a> OutputArea<'a> {
    pub(super) fn new(spec: &'a Artifacts) -> Result<Self, RunnerError> {
        let (temporary, directory) =
            area("bruk-output-").map_err(|e| RunnerError::Process(e.into()))?;
        Ok(Self {
            outputs: &spec.outputs,
            temporary,
            directory,
            revision: None,
            snapshot: None,
        })
    }

    pub(super) fn prepare(
        &mut self,
        env: &mut StepEnv<'_>,
        command: ChildCommand,
        dispatch: &Observation,
    ) -> ChildCommand {
        // Reuse the same sample as the dispatch observation, before any command edits.
        self.revision = dispatch
            .fields
            .get("candidate_revision")
            .filter(|value| super::revision::oid(value).is_some())
            .cloned();
        self.snapshot = dispatch.fields.get("snapshot_sha256").cloned();
        expose(env, command, "BRUK_OUTPUT_DIR", &self.temporary)
    }

    pub(super) fn capture(
        self,
        env: &StepEnv<'_>,
        input: &StepInput<'_>,
    ) -> Result<BTreeMap<String, String>, RunnerError> {
        let error = |e: &'static str| RunnerError::Process(e.into());
        let mut versions = BTreeMap::new();
        for (name, output) in self.outputs {
            if env.control.is_stopped() {
                return Err(RunnerError::Stopped);
            }
            let Some(bytes) = self
                .directory
                .read_optional(&output.path, output.max_bytes)
                .map_err(error)?
            else {
                if output.required {
                    return Err(error("Required artifact output is missing"));
                }
                continue;
            };
            output.validate_bytes(&bytes).map_err(error)?;
            let (Some(store), Some((work, _))) = (&env.store, input.machine) else {
                return Err(error("Local artifact storage is unavailable"));
            };
            let version = store
                .capture_artifact(Capture {
                    work: &work.id,
                    name,
                    media_type: &output.media_type,
                    bytes: &bytes,
                    revision: self.revision.as_deref(),
                    snapshot_sha256: self.snapshot.as_deref(),
                })
                .map_err(error)?;
            versions.insert(format!("{}.artifacts.{name}", work.invoke_id), version);
        }
        Ok(versions)
    }
}

#[cfg(all(test, unix))]
mod tests;
