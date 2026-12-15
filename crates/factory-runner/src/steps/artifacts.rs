//! One fresh private output area for a producing command. It lives outside
//! the checkout, and is discarded even on a failed or cancelled invocation.
use super::{StepEnv, StepInput};
use crate::RunnerError;
use factory_types::ChildCommand;
use factory_workflow_runtime::{
    artifact::{Capture, Directory},
    audit::Observation,
};
use factory_workflows::artifacts::{Artifacts, FileOutput};
use tempfile::TempDir;

pub(super) struct OutputArea<'a> {
    name: &'a str,
    output: &'a FileOutput,
    temporary: TempDir,
    directory: Directory,
    revision: Option<String>,
    snapshot: Option<String>,
}

impl<'a> OutputArea<'a> {
    pub(super) fn new(spec: &'a Artifacts) -> Result<Self, RunnerError> {
        let unavailable =
            |_| RunnerError::Process("Cannot prepare artifact output directory".into());
        let (name, output) = spec.output().map_err(|e| RunnerError::Process(e.into()))?;
        let mut builder = tempfile::Builder::new();
        builder.prefix("bruk-output-");
        #[cfg(unix)]
        builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let temporary = builder.tempdir().map_err(unavailable)?;
        let directory = Directory::open(temporary.path()).map_err(unavailable)?;
        Ok(Self {
            name,
            output,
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
        let path = self.temporary.path();
        env.redactor = env.redactor.with_raw_pairs([(
            "BRUK_OUTPUT_DIR".into(),
            path.to_string_lossy().into_owned(),
        )]);
        command.env("BRUK_OUTPUT_DIR", path)
    }

    pub(super) fn capture(
        self,
        env: &StepEnv<'_>,
        input: &StepInput<'_>,
    ) -> Result<(String, String), RunnerError> {
        if env.control.is_stopped() {
            return Err(RunnerError::Stopped);
        }
        let (Some(store), Some((work, _))) = (&env.store, input.machine) else {
            return Err(RunnerError::Process(
                "Local artifact storage is unavailable".into(),
            ));
        };
        let bytes = self
            .directory
            .read(&self.output.path, self.output.max_bytes)
            .map_err(|e| RunnerError::Process(e.into()))?;
        let version = store
            .capture_artifact(Capture {
                work: &work.id,
                name: self.name,
                media_type: &self.output.media_type,
                bytes: &bytes,
                revision: self.revision.as_deref(),
                snapshot_sha256: self.snapshot.as_deref(),
            })
            .map_err(|e| RunnerError::Process(e.into()))?;
        Ok((
            format!("{}.artifacts.{}", work.invoke_id, self.name),
            version,
        ))
    }
}

#[cfg(all(test, unix))]
mod tests;
