use super::*;
use factory_workflows::machine::Checkpoint;

/// A point a run can rewind to. Deliberate retries replace the outstanding
/// attempt token, even when this snapshot still contains the older one.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    root: Checkpoint,
    children: BTreeMap<NodePath, Checkpoint>,
    history: Vec<Visit>,
    emitted: Vec<Value>,
}

impl Snapshot {
    pub fn run_id(&self) -> &str {
        self.root.run_id()
    }

    pub fn history(&self) -> &[Visit] {
        &self.history
    }
}

impl Execution {
    pub fn run_id(&self) -> &str {
        self.root.run_id()
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            root: self.root.checkpoint(),
            children: self
                .children
                .iter()
                .map(|(path, child)| (path.clone(), child.run.checkpoint()))
                .collect(),
            history: self.history.clone(),
            emitted: self.emitted.clone(),
        }
    }

    /// No entry action, delay choice or pending work is repeated here.
    pub fn resume(frozen: Frozen, live: &Registry, saved: &Snapshot) -> Result<Self, String> {
        let registry = frozen.registry(live)?;
        let machines = compile_children(&frozen, &registry)?;
        let machine = registry
            .compile(&frozen.workflow.document()?)
            .map_err(|e| e.to_string())?;
        let root = machine.restore(&saved.root)?;
        let mut run = Self {
            artifact_store: None,
            root,
            registry,
            frozen,
            machines,
            children: BTreeMap::new(),
            pending: vec![],
            outstanding: BTreeMap::new(),
            history: saved.history.clone(),
            emitted: saved.emitted.clone(),
            taken: vec![],
            outcomes: vec![],
            observed: vec![],
        };
        for (index, visit) in run.history.iter().enumerate() {
            if visit.work.id.run_id != saved.run_id()
                || (visit.ended_ms.is_none() != (visit.result == VisitResult::Pending))
            {
                return Err("Invalid visit identity or status".into());
            }
            if visit.result == VisitResult::Pending
                && run
                    .outstanding
                    .insert(visit.work.id.clone(), index)
                    .is_some()
            {
                return Err("Duplicate pending visit in snapshot".into());
            }
        }
        // Walk the live call tree, so a supplied path can never select a
        // different child machine or provide input to the wrong parent.
        let mut frames = std::collections::VecDeque::from([NodePath::new()]);
        let mut count = 0;
        while let Some(path) = frames.pop_front() {
            let jobs = run
                .frame(&path)
                .ok_or("Missing machine scope")?
                .pending()
                .to_vec();
            for work in jobs {
                let index = *run
                    .outstanding
                    .get(&work.id)
                    .ok_or("Missing outstanding visit")?;
                if run.history[index].work != work {
                    return Err("Outstanding work mismatch".into());
                }
                count += 1;
                let descriptor = run.registry.resolve(&work.src)?;
                // Older checkpoints contain the same pinned work, without
                // the optional visit metadata used by the local index.
                if run.history[index].artifacts.is_none() {
                    run.history[index].artifacts = run.artifact_visit(&path, &work, descriptor)?;
                }
                if let Operation::Composite(id) = &descriptor.operation {
                    let prefix = work.id.path.clone();
                    let snapshot = saved
                        .children
                        .get(&prefix)
                        .ok_or("Missing child checkpoint")?;
                    let child = run
                        .machines
                        .get(id)
                        .ok_or("Missing child definition")?
                        .under_call(run.frame(&path).ok_or("Missing composite caller")?, &work)
                        .restore(snapshot)?;
                    if child.run_id() != saved.run_id()
                        || child.status() != Status::Active
                        || child.context()["inputs"]
                            != run.child_input(
                                &path,
                                &work,
                                descriptor,
                                Some(&child.context()["inputs"]),
                            )?
                    {
                        return Err("Invalid child status or inputs".into());
                    }
                    run.children.insert(
                        prefix.clone(),
                        Child {
                            parent: path.clone(),
                            invocation: work,
                            run: child,
                        },
                    );
                    frames.push_back(prefix);
                }
            }
        }
        if count != run.outstanding.len() || run.children.len() != saved.children.len() {
            return Err("Unexpected outstanding work or child checkpoint".into());
        }
        // Frames are reconstructed breadth-first. Public pending order always
        // matches the same ordered frame walk used during live execution.
        run.pending = run
            .current()
            .into_iter()
            .filter_map(|(_, job)| (!run.children.contains_key(&job.id.path)).then_some(job))
            .collect();
        Ok(run)
    }
}
