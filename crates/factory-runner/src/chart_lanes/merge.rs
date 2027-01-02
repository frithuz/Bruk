use super::*;
use factory_types::SettingsFileContent;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Applied {
    request: WorkId,
    kept: Vec<String>,
    changes: Value,
    conflict: Option<MergeConflict>,
    held: bool,
    /// What each kept lane brought in, for [`ChartLanes::merged_settings`] right after the merge.
    #[serde(skip)]
    brought: Vec<Brought>,
}

#[derive(Clone, Debug)]
struct Brought {
    lane: String,
    tree: String,
    paths: Vec<String>,
}

impl Applied {
    pub(super) fn conflict(&self) -> Option<&MergeConflict> {
        self.conflict.as_ref()
    }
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
    /// There they go by what the merge, or whoever resolved its conflicts,
    /// left in the files: a version that didn't make it has nothing to undo.
    pub(crate) fn merged_settings(&self, pending: &mut Vec<StepSettingsChange>) {
        for block in self.blocks.values().rev() {
            // The lane each change came in from, in the order of `pending`.
            let mut from = vec![];
            pending.retain_mut(|change| {
                let lane = change
                    .dir
                    .as_ref()
                    .and_then(|dir| block.copies.iter().find(|(_, copy)| &copy.dir == dir));
                let Some((id, _)) = lane else {
                    from.push(None);
                    return true;
                };
                if block.stopped.contains(id) {
                    return false;
                }
                let Some(applied) = &block.merge else {
                    from.push(None);
                    return true;
                };
                if !applied.kept.contains(id) {
                    return false;
                }
                change.dir = (block.parent != self.checkout).then(|| block.parent.clone());
                from.push(Some(id.clone()));
                true
            });
            let Some(applied) = &block.merge else {
                continue;
            };
            self.join_settings(block, applied, pending, from);
            pending.retain_mut(|change| {
                if change.dir_or(&self.checkout) != block.parent || change.change.files.is_empty() {
                    return true;
                }
                let redact = |text: &str| self.redactor.redact(text);
                change.change.refresh(&block.parent, redact);
                change.change.requires_review()
            });
        }
        pending.retain(|change| {
            !self
                .retired
                .iter()
                .any(|copy| change.dir.as_ref() == Some(&copy.dir))
        });
    }

    /// Joins those of `pending` that came in from more than one lane (`from`)
    /// with a file in common. The merge left one version of it, so each alone
    /// can't be kept or undone without the other's. What was there before is
    /// the file as the lanes had it without them, which keeps what a lane
    /// changed and someone agreed to, or that needed no review.
    fn join_settings(
        &self,
        block: &Block,
        applied: &Applied,
        pending: &mut Vec<StepSettingsChange>,
        mut from: Vec<Option<String>>,
    ) {
        let redact = |text: &str| self.redactor.redact(text);
        let has =
            |change: &StepSettingsChange, path: &str| change.change.paths().any(|p| p == path);
        let paths: BTreeSet<String> = pending
            .iter()
            .zip(&from)
            .filter(|(_, lane)| lane.is_some())
            .flat_map(|(change, _)| change.change.paths().map(str::to_owned))
            .collect();
        for path in paths {
            let lanes: Vec<_> = applied
                .brought
                .iter()
                .filter(|lane| lane.paths.contains(&path))
                .collect();
            if lanes.len() < 2 {
                continue;
            }
            let read = |tree: &str| lanes::settings_in(&block.parent, tree, &path, redact);
            let versions: Result<Vec<_>, String> = lanes
                .iter()
                .map(|lane| {
                    let waiting = pending.iter().zip(&from).find(|(change, from)| {
                        from.as_ref() == Some(&lane.lane) && has(change, &path)
                    });
                    match waiting.and_then(|(c, _)| c.change.files.iter().find(|f| f.path == path))
                    {
                        Some(file) => Ok(file.before.clone()),
                        None => read(&lane.tree),
                    }
                })
                .collect();
            let start = block.start.as_deref().map(read);
            let before = match (versions, start) {
                (Ok(versions), Some(Ok(start))) => before_all(versions, start),
                _ => Some(SettingsFileContent::Merged),
            };
            for (change, lane) in pending.iter_mut().zip(&from) {
                for file in &mut change.change.files {
                    if lane.is_some() && file.path == path {
                        file.before.clone_from(&before);
                    }
                }
            }
        }
        // Git leaves what it ignores out of the merge.
        let arrived = |path: &str| {
            let mut brought = applied.brought.iter();
            brought.any(|lane| lane.paths.iter().any(|p| p == path))
        };
        let mut at = 0;
        while at < pending.len() {
            let other = (at + 1..pending.len()).find(|&other| {
                from[at].is_some()
                    && from[other].is_some()
                    && pending[at].dir == pending[other].dir
                    && pending[other]
                        .change
                        .paths()
                        .any(|path| arrived(path) && has(&pending[at], path))
            });
            match other {
                Some(other) => {
                    let joined = pending.remove(other);
                    from.remove(other);
                    pending[at].join(joined);
                }
                None => at += 1,
            }
        }
    }
}

/// A file as lanes that started from `start` had it before their changes that wait, `versions`: the
/// one that isn't as it started, if any. More than one have no version in common.
fn before_all(
    versions: Vec<Option<SettingsFileContent>>,
    start: Option<SettingsFileContent>,
) -> Option<SettingsFileContent> {
    let same = |a: &Option<SettingsFileContent>, b: &Option<SettingsFileContent>| {
        SettingsFileContent::same_version(a.as_ref(), b.as_ref())
    };
    if let Some(unkept) = versions.iter().flatten().find(|before| !before.is_kept()) {
        return Some(unkept.clone());
    }
    let mut changed: Vec<&Option<SettingsFileContent>> = vec![];
    for version in &versions {
        if !same(version, &start) && !changed.iter().any(|other| same(other, version)) {
            changed.push(version);
        }
    }
    match changed.as_slice() {
        // With the permissions a change has, which Git doesn't.
        [] => versions.into_iter().next().unwrap_or(start),
        [only] => (*only).clone(),
        _ => Some(SettingsFileContent::Merged),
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
    let brought = trees
        .iter()
        .map(|(lane, tree, paths)| Brought {
            lane: (*lane).clone(),
            tree: tree.clone(),
            paths: paths.clone(),
        })
        .collect();
    Ok(Applied {
        request: work.id.clone(),
        kept,
        changes: Value::Array(summaries),
        conflict,
        held: false,
        brought,
    })
}
