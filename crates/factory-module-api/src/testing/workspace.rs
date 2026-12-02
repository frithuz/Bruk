//! What Bruk's window shows, scripted by the test.

use std::{collections::BTreeMap, sync::Mutex};

use super::lock;
use crate::{
    ModuleError,
    services::{
        DiffSnapshot, ProjectSnapshot, RunSnapshot, StepOutput, StepSnapshot, WorkspaceReadService,
    },
};

#[derive(Debug, Default)]
struct Shown {
    project: Option<ProjectSnapshot>,
    run: Option<RunSnapshot>,
    selected_step: Option<usize>,
    outputs: BTreeMap<usize, StepOutput>,
    diff: Option<DiffSnapshot>,
    reads: usize,
}

/// A [`WorkspaceReadService`] answering from what the test says the window shows. It starts with
/// nothing selected and no run.
#[derive(Debug, Default)]
pub struct MemoryWorkspace {
    shown: Mutex<Shown>,
}

impl MemoryWorkspace {
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects `project` in the sidebar, or nothing.
    pub fn set_project(&self, project: Option<ProjectSnapshot>) {
        lock(&self.shown).project = project;
    }

    /// Opens `run` in the run view, or none, selecting its current step (or none). Its step
    /// outputs and changes are cleared.
    pub fn set_run(&self, run: Option<RunSnapshot>) {
        let mut shown = lock(&self.shown);
        shown.selected_step = run.as_ref().and_then(|run| run.current_step);
        shown.run = run;
        shown.outputs.clear();
        shown.diff = None;
    }

    /// Selects step `number` (from 1) in the run view, or none.
    pub fn select_step(&self, number: Option<usize>) {
        lock(&self.shown).selected_step = number;
    }

    /// The output of step `output.step` of the open run.
    pub fn set_step_output(&self, output: StepOutput) {
        lock(&self.shown).outputs.insert(output.step, output);
    }

    /// What the open run changed.
    pub fn set_diff(&self, diff: Option<DiffSnapshot>) {
        lock(&self.shown).diff = diff;
    }

    /// How many times the module read it.
    pub fn read_count(&self) -> usize {
        lock(&self.shown).reads
    }
}

impl WorkspaceReadService for MemoryWorkspace {
    fn selected_project(&self) -> Result<Option<ProjectSnapshot>, ModuleError> {
        let mut shown = lock(&self.shown);
        shown.reads += 1;
        Ok(shown.project.clone())
    }

    fn active_run(&self) -> Result<Option<RunSnapshot>, ModuleError> {
        let mut shown = lock(&self.shown);
        shown.reads += 1;
        Ok(shown.run.clone())
    }

    fn selected_step(&self) -> Result<Option<StepSnapshot>, ModuleError> {
        let mut shown = lock(&self.shown);
        shown.reads += 1;
        let number = shown.selected_step;
        Ok(shown
            .run
            .as_ref()
            .zip(number)
            .and_then(|(run, number)| run.step(number).cloned()))
    }

    fn step_output(&self, step: usize) -> Result<Option<StepOutput>, ModuleError> {
        let mut shown = lock(&self.shown);
        shown.reads += 1;
        let Some(run) = &shown.run else {
            return Ok(None);
        };
        if run.step(step).is_none() {
            return Ok(None);
        }
        Ok(Some(
            shown
                .outputs
                .get(&step)
                .cloned()
                .unwrap_or_else(|| StepOutput::new(step)),
        ))
    }

    fn run_diff(&self) -> Result<Option<DiffSnapshot>, ModuleError> {
        let mut shown = lock(&self.shown);
        shown.reads += 1;
        if shown.run.is_none() {
            return Ok(None);
        }
        Ok(Some(shown.diff.clone().unwrap_or_default()))
    }
}
