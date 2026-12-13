use super::*;
use crate::machine::Checkpoint;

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

impl Execution {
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
            root,
            registry,
            frozen,
            machines,
            children: BTreeMap::new(),
            pending: vec![],
            outstanding: BTreeMap::new(),
            history: saved.history.clone(),
            emitted: saved.emitted.clone(),
        };
        for (index, visit) in run.history.iter().enumerate() {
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
                        .under(&prefix)
                        .restore(snapshot)?;
                    if child.status() != Status::Active || child.context()["inputs"] != work.input {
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
                } else {
                    run.pending.push(work);
                }
            }
        }
        if count != run.outstanding.len() || run.children.len() != saved.children.len() {
            return Err("Unexpected outstanding work or child checkpoint".into());
        }
        Ok(run)
    }
}
