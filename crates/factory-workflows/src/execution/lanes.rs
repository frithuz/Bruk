//! Bind pending work to the workspace of each enclosing parallel region.
//! Include ancestors across composite calls. Never infer the merge policy.

use super::{Execution, Operation, WorkId};
use crate::{
    NodePath,
    registry::{Kind, sites},
};
use crate::{chart::Document, run_hold::ConflictFile};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lane {
    /// Parallel state, relative to the outermost machine.
    pub block: NodePath,
    pub id: String,
    /// One writable operation anywhere in the lane requires isolation for
    /// the entire visit, even when its first operation is read-only.
    pub writes: bool,
}

impl Execution {
    fn frame_document(&self, prefix: &NodePath) -> Result<Document, String> {
        if prefix.is_empty() {
            return self.frozen.workflow.document();
        }
        let child = self.children.get(prefix).ok_or("Missing composite frame")?;
        let Operation::Composite(name) = &self.registry.resolve(&child.invocation.src)?.operation
        else {
            return Err("Expected a composite workspace".into());
        };
        self.frozen
            .composites
            .get(name)
            .ok_or("Missing child definition")?
            .document()
    }

    /// A conflicting merge without an authored conflict transition must
    /// remain pending. The host can persist the original result and check
    /// the files on resume without applying the trees a second time.
    pub fn merge_result(
        &self,
        id: &WorkId,
        conflicts: &[ConflictFile],
        changes: Value,
    ) -> Result<Option<Value>, String> {
        if self.descriptor(id)?.operation != Operation::Merge {
            return Err("Expected an outstanding merge request".into());
        }
        if !conflicts.is_empty() {
            let doc = self.frame_document(&self.owner(id)?)?;
            let configured=sites(doc.machine()).iter().any(|s|{
                matches!(&s.kind,Kind::Transition{trigger,invoke_id} if trigger=="onDone" && invoke_id.as_deref()==id.path.id())
                    && s.value["guard"]["type"]=="bruk.has_conflicts"
            });
            if !configured {
                return Ok(None);
            }
        }
        let files = conflicts.iter().map(|file| &file.path).collect::<Vec<_>>();
        Ok(Some(
            json!({"status":"completed","output":"","exit_code":0,"changes":changes,"conflicts":conflicts,"files":files}),
        ))
    }

    pub fn lane_stack(&self, id: &WorkId) -> Result<Vec<Lane>, String> {
        let mut prefix = self.owner(id)?;
        let mut stack = vec![];
        loop {
            let frame = self.children.get(&prefix);
            let doc = self.frame_document(&prefix)?;
            let declarations = sites(doc.machine());
            for owner in declarations
                .iter()
                .rev()
                .filter(|s| s.kind == Kind::State && s.value["type"] == "parallel")
            {
                let mut block = prefix.clone();
                for part in owner.state.ids() {
                    block.push(part);
                }
                if !id.path.is_within(&block) || id.path.ids().len() <= block.ids().len() + 1 {
                    continue;
                }
                let name = &id.path.ids()[block.ids().len()];
                let lane = owner.state.child(name);
                let mut writes = false;
                for call in declarations.iter().filter(|s| {
                    s.kind == Kind::Invoke && (s.state == lane || s.state.is_within(&lane))
                }) {
                    let src = call.value["src"]
                        .as_str()
                        .ok_or("Missing invocation source")?;
                    if self
                        .registry
                        .resolve(src)?
                        .writes_workspace(&call.value["input"])
                    {
                        writes = true;
                        break;
                    }
                }
                stack.push(Lane {
                    block,
                    id: name.clone(),
                    writes,
                });
            }
            let Some(child) = frame else {
                break;
            };
            prefix = child.parent.clone();
        }
        stack.reverse();
        Ok(stack)
    }

    /// Resolve a workspace reference relative to this invocation's machine.
    pub fn workspace_block(&self, id: &WorkId, name: &str) -> Result<NodePath, String> {
        let mut path = self.owner(id)?;
        for part in name.parse::<NodePath>().map_err(|e| e.to_string())?.ids() {
            path.push(part);
        }
        Ok(path)
    }
}
