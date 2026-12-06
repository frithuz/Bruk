//! What's wrong with a workflow's shape, as its graph finds it.

use std::collections::{BTreeMap, BTreeSet};

use thiserror::Error;

use super::outputs::StepOutputProblem;
use super::{EdgeTarget, GraphEdge, NodeId, RunEnd, WorkflowGraph};
use crate::definitions::{CatalogError, DiagnosticSeverity};

/// Something wrong with a workflow's (or a composite's) shape. Those of
/// [`DiagnosticSeverity::Error`] keep a run of it from starting ([`WorkflowGraph::refusal`]); the
/// rest are Validate's warnings.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GraphProblem {
    /// A composite step whose composite uses itself, through the composites `chain` names
    /// (`project/a → project/b → project/a`), so opening it would never end.
    #[error("its composites use themselves ({chain})")]
    CompositeCycle {
        /// The step of the workflow's own that leads to it.
        step: String,
        chain: String,
    },
    /// A step or block whose id isn't an identifier, which can't be trusted in what's named after
    /// it: its outputs, its place in the workflow, and the files a run keeps for it.
    #[error("{}", CatalogError::InvalidStepId(.id.clone()))]
    InvalidStepId {
        /// The step of the workflow's own it is, or is in.
        step: String,
        id: String,
    },
    /// A step or block with the id of another of its template scope's (the workflow's own steps,
    /// those inside its loops included, or a composite's), so its place in the workflow and its
    /// outputs would be the other's too.
    #[error("more than one step has the id '{id}': each step needs one of its own")]
    DuplicateStepId {
        /// The step of the workflow's own it is, or is in.
        step: String,
        id: String,
    },
    /// A step nothing in the workflow leads to.
    #[error("step '{name}' never runs: {why}")]
    Unreachable {
        /// The step of the workflow's own it is, or is in.
        step: String,
        /// Its name.
        name: String,
        why: String,
    },
    /// A step or block directly in a loop whose `on_failure:` says `then:` (BRUK-170): there the
    /// handler runs and the attempt goes on whatever it says, for the loop to judge.
    #[error(
        "step '{name}': `then:` has no effect directly inside a loop; the loop judges the attempt"
    )]
    ThenInLoop {
        /// The step of the workflow's own it is, or is in.
        step: String,
        /// Its name.
        name: String,
    },
    /// A step output read where it gives nothing, or may give nothing.
    #[error(transparent)]
    Output(StepOutputProblem),
}

impl GraphProblem {
    pub fn severity(&self) -> DiagnosticSeverity {
        match self {
            Self::CompositeCycle { .. }
            | Self::InvalidStepId { .. }
            | Self::DuplicateStepId { .. } => DiagnosticSeverity::Error,
            Self::Unreachable { .. } | Self::ThenInLoop { .. } | Self::Output(_) => {
                DiagnosticSeverity::Warning
            }
        }
    }

    /// Whether it keeps a run from starting.
    pub fn refuses_run(&self) -> bool {
        self.severity() == DiagnosticSeverity::Error
    }

    /// The id of the step of the workflow's own (not a composite's) it is about: the step itself,
    /// or the composite step it's in. `None` for a step output, which names what reads it.
    pub fn step(&self) -> Option<&str> {
        match self {
            Self::CompositeCycle { step, .. }
            | Self::InvalidStepId { step, .. }
            | Self::DuplicateStepId { step, .. }
            | Self::Unreachable { step, .. }
            | Self::ThenInLoop { step, .. } => Some(step),
            Self::Output(_) => None,
        }
    }
}

impl WorkflowGraph {
    /// The steps of its own template scope nothing leads to from where a run starts, with why each
    /// never runs: what `why` says for it, or that nothing leads to it. A composite's own graph
    /// says which of its steps never run.
    pub(super) fn never_run(&self, why: &BTreeMap<NodeId, String>) -> Vec<GraphProblem> {
        let (reached, _) = self.reach(|_, _| false);
        self.nodes
            .iter()
            .enumerate()
            .filter(|(index, node)| node.scope.is_none() && !reached.contains(&NodeId(*index)))
            .filter_map(|(index, node)| {
                let step = node.step()?;
                Some(GraphProblem::Unreachable {
                    step: self
                        .own_step_around(node.region)
                        .unwrap_or(step.id())
                        .to_owned(),
                    name: step.name().to_owned(),
                    why: why
                        .get(&NodeId(index))
                        .cloned()
                        .unwrap_or_else(|| "nothing in the workflow leads to it".to_owned()),
                })
            })
            .collect()
    }

    /// The nodes a run can reach from where it starts, along every edge but those `skip` says
    /// (given the node it leaves), and whether it can succeed that way.
    pub(super) fn reach(
        &self,
        skip: impl Fn(NodeId, &GraphEdge) -> bool,
    ) -> (BTreeSet<NodeId>, bool) {
        self.reach_from(self.entry.into_iter().collect(), skip)
    }

    /// [`Self::reach`] from `starts` rather than where a run starts, `starts` included.
    pub(super) fn reach_from(
        &self,
        starts: Vec<NodeId>,
        skip: impl Fn(NodeId, &GraphEdge) -> bool,
    ) -> (BTreeSet<NodeId>, bool) {
        let mut reached = BTreeSet::new();
        let mut succeeds = false;
        let mut ahead = starts;
        while let Some(node) = ahead.pop() {
            if !reached.insert(node) {
                continue;
            }
            for edge in self.edges_from(node) {
                if skip(node, edge) {
                    continue;
                }
                match edge.to {
                    EdgeTarget::Node(next) => ahead.push(next),
                    EdgeTarget::End(RunEnd::Succeeded) => succeeds = true,
                    EdgeTarget::End(RunEnd::Failed) => {}
                }
            }
        }
        (reached, succeeds)
    }
}
