use super::{Execution, NodePath, Status};
use factory_workflows::frozen::PlannedWork;
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

impl Execution {
    /// Use the actual configuration of every running composite. In particular
    /// re-opening a run must not check work the child has already passed.
    pub fn planned_work(&self) -> Result<Vec<PlannedWork>, String> {
        if self.status() != Status::Active {
            return Ok(vec![]);
        }
        let mut frames = BTreeMap::from([(NodePath::new(), self.active_states())]);
        for (prefix, child) in &self.children {
            frames.insert(prefix.clone(), child.run.active_states());
        }
        let mut jobs = self
            .frozen
            .planned_work_in_frames(&self.registry, &frames)?;
        // Concurrent invocations on ancestors of the active leaves are
        // known exactly, regardless of the static prediction.
        for job in self.pending() {
            if !jobs.iter().any(|candidate| candidate.path == job.id.path) {
                jobs.push(PlannedWork {
                    title: job.invoke_id.clone(),
                    path: job.id.path.clone(),
                    src: job.src.clone(),
                    input: job.input.clone(),
                });
            }
        }
        Ok(jobs)
    }

    /// Consult the host on every check, including every resume. Availability
    /// and credentials are deliberately absent from the frozen definition.
    pub fn preflight_agents(
        &self,
        mut check: impl FnMut(&PlannedWork) -> Result<(), String>,
    ) -> Result<(), String> {
        for job in self.planned_work()? {
            if job.src == "bruk.agent" {
                check(&job)?;
            }
        }
        Ok(())
    }
}
