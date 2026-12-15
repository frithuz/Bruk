//! Separate private input and output areas for each invocation. Only
//! explicitly bound, verified copies enter the input directory.
use super::{StepEnv, StepInput};
use crate::RunnerError;
use factory_modules::{SessionEnvironment, SessionRequest};
use factory_types::ChildCommand;
use factory_workflow_runtime::{
    artifact::{Capture, Directory},
    audit::Observation,
    execution::Execution,
};
use factory_workflows::{
    artifacts::{Artifacts, FileSpec},
    machine::Work,
    registry::Descriptor,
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

#[derive(Default)]
pub(crate) struct BoundFiles {
    spec: Artifacts,
    pub(super) inputs: Option<TempDir>,
    pub(crate) supplied: Vec<String>,
}

/// Run before journal dispatch or starting an executor. The chart has
/// already bound the version IDs from this invocation's visible scope.
pub(crate) fn inputs(
    execution: &Execution,
    work: &Work,
    desc: &Descriptor,
) -> Result<BoundFiles, &'static str> {
    let Some(spec) = desc
        .artifacts(&work.input)
        .map_err(|_| "Invalid artifact declarations")?
    else {
        return Ok(BoundFiles::default());
    };
    if spec.inputs.is_empty() {
        return Ok(BoundFiles {
            spec,
            ..Default::default()
        });
    }
    // A reviewer sees the pinned versions through the local reader. Do
    // the same dispatch checks, without making a second copy on disk.
    let area = if work.review_id().is_some() {
        None
    } else {
        Some(area("bruk-input-")?)
    };
    let mut supplied = vec![];
    for (name, file) in &spec.inputs {
        let Some(bytes) = execution.read_input(&work.id, name)? else {
            continue;
        };
        if let Some((_, directory)) = &area {
            directory
                .create(&file.path)
                .and_then(|mut file| file.write_all(&bytes))
                .map_err(|_| "Cannot prepare artifact input")?;
        }
        supplied.push(name.clone());
    }
    Ok(BoundFiles {
        spec,
        inputs: area.map(|(temporary, _)| temporary),
        supplied,
    })
}

/// Both agent sessions and module operations get the same private
/// directories through the existing, short-lived environment lease.
pub(super) struct Exchange<'a> {
    inputs: Option<&'a TempDir>,
    outputs: Option<OutputArea<'a>>,
}

impl<'a> Exchange<'a> {
    pub(super) fn prepare(
        env: &mut StepEnv<'_>,
        input: &StepInput<'a>,
    ) -> Result<Self, RunnerError> {
        let files = input.machine.map(|(_, dispatch)| &dispatch.files);
        let inputs = files.and_then(|files| files.inputs.as_ref());
        let outputs = files
            .filter(|files| !files.spec.outputs.is_empty())
            .map(|files| {
                let mut area = OutputArea::new(&files.spec)?;
                let fact = super::revision::capture(
                    env,
                    Observation::new("artifact.dispatch", "local", "unknown"),
                );
                area.sample(&fact);
                Ok::<_, RunnerError>(area)
            })
            .transpose()?;
        let exchange = Self { inputs, outputs };
        if exchange.directories().next().is_some() {
            env.redactor = env.redactor.with_raw_pairs(
                exchange
                    .directories()
                    .map(|(key, dir)| (key.into(), dir.path().to_string_lossy().into_owned())),
            );
        }
        Ok(exchange)
    }

    pub(super) fn reply(&self) -> bool {
        self.outputs
            .as_ref()
            .is_some_and(|area| area.outputs.values().any(FileSpec::is_reply))
    }

    fn directories(&self) -> impl Iterator<Item = (&'static str, &TempDir)> {
        let output = self
            .outputs
            .as_ref()
            .filter(|area| area.outputs.values().any(|file| !file.is_reply()))
            .map(|area| &area.temporary);
        [("BRUK_INPUT_DIR", self.inputs), ("BRUK_OUTPUT_DIR", output)]
            .into_iter()
            .filter_map(|(name, dir)| Some((name, dir?)))
    }

    pub(super) fn environment(&self, mut vars: SessionEnvironment) -> SessionEnvironment {
        for (key, dir) in self.directories() {
            vars = vars.with_secret(key, dir.path().to_string_lossy());
        }
        vars
    }

    pub(super) fn protect(&self, request: SessionRequest) -> SessionRequest {
        if self.inputs.is_some() || self.outputs.is_some() {
            request.with_private_artifacts()
        } else {
            request
        }
    }

    pub(super) fn attach(
        &self,
        mut request: SessionRequest,
        additional_dirs: bool,
    ) -> SessionRequest {
        request.environment = self.environment(request.environment);
        // Providers without extra-folder support can use process variables
        // only where their existing command sandbox allows it.
        if !additional_dirs {
            return request;
        }
        for (key, dir) in self.directories() {
            request = request.with_additional_dir(dir.path());
            // File-only reviewers cannot look up process variables. Keep
            // private paths out of chart arguments and rendered prompts.
            request
                .system_instructions
                .get_or_insert_default()
                .push_str(&format!("\nWorkflow directory {key} = {:?}\n", dir.path()));
        }
        request
    }

    pub(super) fn capture(
        self,
        env: &StepEnv<'_>,
        input: &StepInput<'_>,
        reply: Option<&str>,
    ) -> Result<BTreeMap<String, String>, RunnerError> {
        self.outputs.map_or_else(
            || Ok(BTreeMap::new()),
            |area| area.capture(env, input, reply),
        )
    }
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
        self.sample(dispatch);
        expose(env, command, "BRUK_OUTPUT_DIR", &self.temporary)
    }

    fn sample(&mut self, dispatch: &Observation) {
        // Reuse the same sample as the dispatch observation, before any command edits.
        self.revision = dispatch
            .fields
            .get("candidate_revision")
            .filter(|value| super::revision::oid(value).is_some())
            .cloned();
        self.snapshot = dispatch.fields.get("snapshot_sha256").cloned();
    }

    pub(super) fn capture(
        self,
        env: &StepEnv<'_>,
        input: &StepInput<'_>,
        reply: Option<&str>,
    ) -> Result<BTreeMap<String, String>, RunnerError> {
        let error = |e: &'static str| RunnerError::Process(e.into());
        let mut versions = BTreeMap::new();
        for (name, output) in self.outputs {
            if env.control.is_stopped() {
                return Err(RunnerError::Stopped);
            }
            let file;
            let bytes = if output.is_reply() {
                reply.filter(|text| !text.is_empty()).map(str::as_bytes)
            } else {
                file = self
                    .directory
                    .read_optional(&output.path, output.max_bytes)
                    .map_err(error)?;
                file.as_deref()
            };
            let Some(bytes) = bytes else {
                if output.required {
                    return Err(error("Required artifact output is missing"));
                }
                continue;
            };
            output.validate_bytes(bytes).map_err(error)?;
            let (Some(store), Some((work, _))) = (&env.store, input.machine) else {
                return Err(error("Local artifact storage is unavailable"));
            };
            let version = store
                .capture_artifact(Capture {
                    work: &work.id,
                    name,
                    media_type: &output.media_type,
                    schema_version: output.schema.as_ref().map(|schema| schema.version),
                    sensitive: env.redactor.matches_bytes(bytes)
                        || env.redactor.matches_bytes(output.media_type.as_bytes()),
                    bytes,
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
