use super::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Applied {
    request: WorkId,
    kept: Vec<String>,
    changes: Value,
    conflict: Option<MergeConflict>,
    held: bool,
}

impl ChartLanes {
    /// A held merge remains an outstanding invocation until the conflicting
    /// files are resolved. Work awaiting stops consumes no worker slot.
    pub(crate) fn service(
        &mut self,
        run: &Execution,
        work: &Work,
    ) -> Result<Option<Value>, String> {
        let operation = &run.descriptor(&work.id)?.operation;
        let name = work.input["block"]
            .as_str()
            .ok_or("Missing parallel state for workspace request")?;
        let members = run.workspace_members(&work.id, name)?;
        let block = run.workspace_block(&work.id, name)?;
        if self
            .active
            .iter()
            .any(|a| a.lanes.iter().any(|l| l.block == block))
        {
            return Ok(None);
        }
        match operation {
            Operation::AwaitStops => Ok(Some(
                json!({"status":"completed","output":"","exit_code":0}),
            )),
            Operation::Merge => {
                let requested = work.input["lanes"]
                    .as_array()
                    .ok_or("Expected selected lane IDs")?;
                let kept = members
                    .into_iter()
                    .filter(|id| requested.iter().any(|v| v == id))
                    .collect::<Vec<_>>();
                if kept.len() != requested.len() {
                    return Err("Unknown or repeated lane in merge request".into());
                }
                if !self.blocks.contains_key(&block) {
                    // A block containing only empty lanes has no workspace.
                    return run.merge_result(&work.id, &[], json!([]));
                }
                let state = self.blocks.get_mut(&block).unwrap();
                if state.merge.is_none() {
                    let result = apply(&self.root, &self.redactor, state, work, kept)?;
                    state.merge = Some(result);
                }
                let applied = state.merge.as_mut().unwrap();
                if applied.request != work.id {
                    return Err(format!("Block {block} has already been merged"));
                }
                let files = if let Some(conflict) = &applied.conflict {
                    if applied.held {
                        lanes::conflicts_left(conflict)
                    } else {
                        conflict.files.clone()
                    }
                } else {
                    vec![]
                };
                let outcome = run.merge_result(&work.id, &files, applied.changes.clone())?;
                applied.held = outcome.is_none();
                if files.is_empty() {
                    applied.conflict = None;
                }
                Ok(outcome)
            }
            Operation::VerifyResolution => {
                let applied = self
                    .blocks
                    .get_mut(&block)
                    .and_then(|s| s.merge.as_mut())
                    .ok_or("No merge to verify")?;
                let conflict = applied
                    .conflict
                    .as_ref()
                    .ok_or("No pending conflict to verify")?;
                if json!(conflict.files) != work.input["conflicts"] {
                    return Err("Resolution refers to a different conflict".into());
                }
                if !applied.held
                    && let Some(lane) = work.input["keep"].as_str()
                {
                    lanes::keep_lane_version(conflict, lane)?;
                }
                let remaining = lanes::conflicts_left(conflict);
                if !remaining.is_empty() {
                    // The resolver has already run. Persist only this check
                    // so resume cannot run it or apply the merge twice.
                    applied.held = true;
                    return Ok(None);
                }
                applied.conflict = None;
                applied.held = false;
                Ok(Some(
                    json!({"resolved":true,"conflicts":[],"output":"","exit_code":0,"status":"completed"}),
                ))
            }
            _ => Err("Expected a merge, verification, or cancellation barrier".into()),
        }
    }

    pub(crate) fn conflict(&self) -> Option<&MergeConflict> {
        self.blocks
            .values()
            .filter_map(|b| b.merge.as_ref())
            .filter(|m| m.held)
            .find_map(|m| m.conflict.as_ref())
    }

    /// Settings changes follow only the selected copies. An inner merge can
    /// promote a hold into another lane before it reaches the main checkout.
    pub(crate) fn merged_settings(&self, pending: &mut Vec<StepSettingsChange>) {
        pending.retain_mut(|change| {
            for block in self.blocks.values().rev() {
                let Some(dir) = &change.dir else {
                    break;
                };
                let Some((id, _)) = block.copies.iter().find(|(_, copy)| &copy.dir == dir) else {
                    continue;
                };
                if block.stopped.contains(id) {
                    return false;
                }
                let Some(applied) = &block.merge else {
                    continue;
                };
                if !applied.kept.contains(id) {
                    return false;
                }
                change.dir = (block.parent != self.checkout).then(|| block.parent.clone());
            }
            !self
                .retired
                .iter()
                .any(|copy| change.dir.as_ref() == Some(&copy.dir))
        });
    }
}

fn apply(
    root: &Path,
    redactor: &SecretRedactor,
    block: &Block,
    work: &Work,
    kept: Vec<String>,
) -> Result<Applied, String> {
    let mut summaries = vec![];
    let mut trees = vec![];
    let scratch = root.join("merge.index");
    for name in &kept {
        if block.stopped.contains(name) {
            return Err(format!("Cannot merge stopped lane {name}"));
        }
        let Some(copy) = block.copies.get(name) else {
            continue;
        };
        let tree = lanes::tree_of(&copy.dir, &scratch, &copy.links)?;
        let changes = lanes::changes_between(&copy.dir, &copy.start, &tree)?;
        summaries.push(json!({"id":name,"summary":redactor.redact(&changes.summary),"diff":redactor.redact(&changes.diff)}));
        trees.push((name, tree, changes.paths));
    }
    let selected = trees
        .iter()
        .map(|(lane, tree, paths)| lanes::KeptLane { lane, tree, paths })
        .collect::<Vec<_>>();
    let conflict = if let Some(start) = &block.start
        && !selected.is_empty()
    {
        if lanes::tree_of(&block.parent, &scratch, &[])? != *start {
            return Err("Cannot merge over changes made in the parent checkout".into());
        }
        lanes::merge_into(
            &block.parent,
            start,
            &selected,
            work.input["block"].as_str().unwrap_or_default(),
            &scratch,
            &root.join("merge-files"),
        )?
    } else {
        None
    };
    Ok(Applied {
        request: work.id.clone(),
        kept,
        changes: Value::Array(summaries),
        conflict,
        held: false,
    })
}
