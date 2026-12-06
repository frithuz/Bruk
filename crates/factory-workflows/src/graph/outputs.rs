//! Step outputs read where they give nothing, or may give nothing (BRUK-147).
//!
//! A step reads what an earlier step gave as `{{ steps.<id>.<name> }}`. It gets nothing when no
//! step of its template scope has the id, when that step doesn't give `<name>`, or when that step
//! doesn't always run before it: it comes later, or later in the loop both are in, or only once a
//! step or block fails. It may get nothing, too, from a step that failed under an `on_failure:`
//! that goes on with `then: continue` (BRUK-170). Validate warns about each.

use std::collections::BTreeMap;

use thiserror::Error;

use super::{
    EdgeTarget, HandlerThen, Handles, NodeId, NodeKind, RegionId, RegionKind, WorkflowGraph,
};
use crate::definitions::{
    BrukCatalog, CompositeDef, CompositeStepDef, LoopNodeDef, WorkflowNodeDef, node_templates,
};
use crate::step_context::{TemplateRef, template_expressions};

/// What every step Bruk runs itself gives the steps after it, as the runner records it, but for a
/// composite, a loop, *Set issue status* and a `fail` step: `steps.<id>.output`, `.stdout`,
/// `.stderr` and `.exit_code`. A module step gives these and the outputs its step type declares,
/// and an approval gate these and [`GATE_CHOICE_OUTPUT`].
pub const STEP_OUTPUTS: [&str; 4] = ["output", "stdout", "stderr", "exit_code"];

/// What a person picked at an approval gate (BRUK-171), which it gives beside [`STEP_OUTPUTS`]:
/// `steps.<id>.choice` is `approve`, `request_changes` or the id of one of its own choices.
pub const GATE_CHOICE_OUTPUT: &str = "choice";

/// Something in a workflow or a composite that reads a step's output and would get nothing, or may
/// get nothing, or an agent step's `outputs`, which nothing fills (BRUK-147). Validate warns about
/// each.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StepOutputProblem {
    /// An agent step's `outputs:`: an agent step gives only [`STEP_OUTPUTS`].
    #[error(
        "step '{step}' has `outputs`, which agent steps don't use: read its reply as '{{{{ steps.{id}.output }}}}'"
    )]
    AgentOutputs {
        /// The step's name.
        step: String,
        /// The step's id.
        id: String,
    },
    /// A `{{ steps.<id>.<name> }}` whose `<id>` no step has.
    #[error("{reader} reads '{{{{ {expression} }}}}', but no step has the id '{id}'")]
    UnknownStep {
        /// What reads it: `step '<name>'`, or a composite's `output '<name>'`.
        reader: String,
        /// The expression, as written.
        expression: String,
        /// The id it names.
        id: String,
    },
    /// A `{{ steps.<id>.<name> }}` whose step doesn't give `<name>`.
    #[error(
        "{reader} reads '{{{{ {expression} }}}}', which step '{step}' doesn't give: {}",
        gives_phrase(.gives)
    )]
    NotGiven {
        /// What reads it: `step '<name>'`, or a composite's `output '<name>'`.
        reader: String,
        /// The expression, as written.
        expression: String,
        /// The name of the step it names.
        step: String,
        /// What that step gives, by name.
        gives: Vec<String>,
    },
    /// A `{{ steps.<id>.<name> }}` whose step doesn't always run before what reads it (BRUK-167):
    /// it comes later (in a loop, read the previous attempt's as
    /// `{{ loop.previous.<id>.<name> }}`), or runs only once a loop has run out of attempts.
    #[error(
        "{reader} reads '{{{{ {expression} }}}}' where it may be missing: step '{step}' doesn't always run before it"
    )]
    NotYetRun {
        /// What reads it: `step '<name>'`, or a composite's `output '<name>'`.
        reader: String,
        /// The expression, as written.
        expression: String,
        /// The name of the step it names.
        step: String,
    },
    /// A `{{ steps.<id>.<name> }}` read after its step's (or block's) `on_failure:` goes on with
    /// `then: continue` (BRUK-170): once the step fails, the run goes on without what it gives.
    #[error(
        "{reader} reads '{{{{ {expression} }}}}' where it may be missing: step '{step}' may have failed, and its `on_failure:` goes on with `then: continue`"
    )]
    MayHaveFailed {
        /// What reads it: `step '<name>'`, or a composite's `output '<name>'`.
        reader: String,
        /// The expression, as written.
        expression: String,
        /// The name of the step it names.
        step: String,
    },
    /// A loop's exit condition on a step that isn't one of the loop's own: it checks only what
    /// those gave in the attempt.
    #[error(
        "loop '{lp}' has an exit condition on '{step}', which isn't one of its steps, so it reads nothing"
    )]
    ExitConditionStep {
        /// The loop's name.
        lp: String,
        /// The step id the condition names.
        step: String,
    },
}

/// What a step gives, `gives`, as [`StepOutputProblem::NotGiven`] says it: `it gives output,
/// stdout, stderr and exit_code`, or `it gives none`.
fn gives_phrase(gives: &[String]) -> String {
    match gives {
        [] => "it gives none".to_owned(),
        [only] => format!("it gives {only}"),
        [rest @ .., last] => format!("it gives {} and {last}", rest.join(", ")),
    }
}

/// What reads step outputs in a graph's own template scope, in the order the workflow lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Reader {
    /// A step: what it renders, and for an agent step its `outputs:`.
    Step(NodeId),
    /// A loop's exit conditions, which read what its own steps (`own`, by id) gave in the attempt.
    ExitConditions { region: RegionId, own: Vec<String> },
    /// A composite step's `with`, rendered as the run goes into its composite, at its first node
    /// `at` (`None` for a composite with no steps).
    CompositeWith {
        region: RegionId,
        at: Option<NodeId>,
    },
    /// A composite's own `outputs`, rendered once its steps are done.
    Outputs(BTreeMap<String, String>),
}

/// A step or block of a graph's own template scope, which `steps.<id>` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Giver {
    /// A step, or a loop's check, for the loop.
    Node(NodeId),
    /// A composite step's composite, which gives its outputs once the run comes out of it.
    Region(RegionId),
}

/// What a [`Giver`] is, for what it gives.
pub(super) enum GiverDef<'g> {
    Step(&'g WorkflowNodeDef),
    Loop(&'g LoopNodeDef),
    Composite {
        step: &'g CompositeStepDef,
        composite: &'g CompositeDef,
    },
}

impl GiverDef<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Step(step) => step.name(),
            Self::Loop(lp) => &lp.name,
            Self::Composite { step, .. } => &step.name,
        }
    }

    /// What it gives the steps after it, as the runner records it, by name; `None` when Validate
    /// can't tell, so any name counts. [`STEP_OUTPUTS`], but for an approval gate, which gives
    /// its `choice` too; a composite, which gives its `outputs` (the first in alphabetical order
    /// also as `output`), when `catalog` has it for a composite step that stayed a step; a loop
    /// and *Set issue status*, which give nothing; and a module step, whose step type only its
    /// module knows.
    pub(super) fn gives(&self, catalog: Option<&BrukCatalog>) -> Option<Vec<String>> {
        let step_outputs = || STEP_OUTPUTS.iter().map(|name| (*name).to_owned());
        match self {
            Self::Step(
                WorkflowNodeDef::AgentTask(_)
                | WorkflowNodeDef::ShellCommand(_)
                | WorkflowNodeDef::CommentOnIssue(_)
                | WorkflowNodeDef::OpenPullRequest(_),
            ) => Some(step_outputs().collect()),
            Self::Step(WorkflowNodeDef::ApprovalGate(_)) => Some(
                step_outputs()
                    .chain(std::iter::once(GATE_CHOICE_OUTPUT.to_owned()))
                    .collect(),
            ),
            Self::Step(WorkflowNodeDef::Composite(step)) => {
                Some(composite_gives(catalog?.resolve_composite(&step.uses)?))
            }
            Self::Composite { composite, .. } => Some(composite_gives(composite)),
            Self::Loop(_)
            | Self::Step(
                WorkflowNodeDef::Loop(_)
                | WorkflowNodeDef::SetIssueStatus(_)
                | WorkflowNodeDef::Fail(_),
            ) => Some(Vec::new()),
            Self::Step(WorkflowNodeDef::ModuleStep(_)) => None,
        }
    }
}

/// What a composite step gives: its composite's `outputs`, the first also as `output`.
fn composite_gives(composite: &CompositeDef) -> Vec<String> {
    if composite.outputs.is_empty() {
        return Vec::new();
    }
    let named = composite.outputs.keys().filter(|name| *name != "output");
    std::iter::once("output".to_owned())
        .chain(named.cloned())
        .collect()
}

/// What a [`Giver`] gives, by name ([`GiverDef::gives`]).
pub(super) type Gives<'a> = dyn Fn(&GiverDef<'_>) -> Option<Vec<String>> + 'a;

/// Where a reader reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadAt {
    Node(NodeId),
    /// Once the steps are done, where a run succeeds.
    End,
}

/// How the step outputs are checked.
#[derive(Debug, Clone, Copy)]
pub(super) struct OutputCheck {
    /// A step id the graph's own scope doesn't have may still read something.
    pub(super) open: bool,
    /// Only whether each `{{ steps.<id>.<name> }}` names an output its step gives: not agent
    /// steps' `outputs`, loops' exit conditions, or whether the step runs first.
    pub(super) references_only: bool,
}

impl WorkflowGraph {
    /// The `{{ steps.<id>.<name> }}` its own steps render that name an output one of its module
    /// steps doesn't give, each once: [`STEP_OUTPUTS`] and those its step type declares in
    /// `declared` (by `uses`). A module step whose step type `declared` doesn't have isn't
    /// checked. Only the modules that are on know what their step types give, so this is checked
    /// apart from [`Self::problems`].
    pub fn module_step_output_problems(
        &self,
        declared: &BTreeMap<String, Vec<String>>,
    ) -> Vec<StepOutputProblem> {
        let gives = |giver: &GiverDef<'_>| match giver {
            GiverDef::Step(WorkflowNodeDef::ModuleStep(step)) => {
                declared.get(step.uses.trim()).map(|outputs| {
                    STEP_OUTPUTS
                        .iter()
                        .map(|name| (*name).to_owned())
                        .chain(outputs.iter().cloned())
                        .collect()
                })
            }
            _ => None,
        };
        self.output_problems(
            &gives,
            OutputCheck {
                open: true,
                references_only: true,
            },
        )
    }

    /// What reads nothing, or may read nothing, among the step outputs its own steps (and a
    /// composite's `outputs`) read, and its agent steps' `outputs`, which do nothing, each once,
    /// in the order the workflow lists them.
    pub(super) fn output_problems(
        &self,
        gives: &Gives<'_>,
        check: OutputCheck,
    ) -> Vec<StepOutputProblem> {
        let mut found = Vec::new();
        for reader in &self.readers {
            match reader {
                Reader::Step(id) => {
                    let Some(step) = self.node(*id).step() else {
                        continue;
                    };
                    if let WorkflowNodeDef::AgentTask(agent) = step
                        && !check.references_only
                        && !agent.outputs.is_empty()
                    {
                        push(
                            &mut found,
                            StepOutputProblem::AgentOutputs {
                                step: agent.name.clone(),
                                id: agent.id.clone(),
                            },
                        );
                    }
                    let reader = format!("step '{}'", step.name());
                    for template in node_templates(step) {
                        self.check_references(
                            &reader,
                            template,
                            Some(ReadAt::Node(*id)),
                            gives,
                            check,
                            &mut found,
                        );
                    }
                }
                Reader::ExitConditions { region, own } => {
                    let RegionKind::Loop { def, .. } = &self.region(*region).kind else {
                        continue;
                    };
                    if check.references_only {
                        continue;
                    }
                    for condition in &def.exit_conditions {
                        if !own.contains(&condition.step) {
                            push(
                                &mut found,
                                StepOutputProblem::ExitConditionStep {
                                    lp: def.name.clone(),
                                    step: condition.step.clone(),
                                },
                            );
                        }
                    }
                }
                Reader::CompositeWith { region, at } => {
                    let RegionKind::Composite { step, .. } = &self.region(*region).kind else {
                        continue;
                    };
                    let reader = format!("step '{}'", step.name);
                    for template in step.with.values() {
                        self.check_references(
                            &reader,
                            template,
                            at.map(ReadAt::Node),
                            gives,
                            check,
                            &mut found,
                        );
                    }
                }
                Reader::Outputs(outputs) => {
                    for (name, template) in outputs {
                        self.check_references(
                            &format!("output '{name}'"),
                            template,
                            Some(ReadAt::End),
                            gives,
                            check,
                            &mut found,
                        );
                    }
                }
            }
        }
        found
    }

    /// Adds to `found` the `{{ steps.<id>.<name> }}` in `template`, which `reader` renders at
    /// `at` (`None` where it can't be told), that read nothing or may read nothing.
    fn check_references(
        &self,
        reader: &str,
        template: &str,
        at: Option<ReadAt>,
        gives: &Gives<'_>,
        check: OutputCheck,
        found: &mut Vec<StepOutputProblem>,
    ) {
        for expression in template_expressions(template) {
            let TemplateRef::StepOutput(key) = TemplateRef::parse(expression) else {
                continue;
            };
            if key.is_empty() {
                continue;
            }
            let (id, name) = key.split_once('.').unwrap_or((key, ""));
            let problem = match self.givers.get(id) {
                None if check.open => continue,
                None => StepOutputProblem::UnknownStep {
                    reader: reader.to_owned(),
                    expression: expression.to_owned(),
                    id: id.to_owned(),
                },
                Some(giver) => {
                    let def = self.giver_def(*giver);
                    match gives(&def) {
                        Some(gives) if !gives.iter().any(|given| given == name) => {
                            StepOutputProblem::NotGiven {
                                reader: reader.to_owned(),
                                expression: expression.to_owned(),
                                step: def.name().to_owned(),
                                gives,
                            }
                        }
                        _ if !check.references_only
                            && at.is_some_and(|at| !self.runs_before(*giver, at)) =>
                        {
                            StepOutputProblem::NotYetRun {
                                reader: reader.to_owned(),
                                expression: expression.to_owned(),
                                step: def.name().to_owned(),
                            }
                        }
                        _ if !check.references_only
                            && at.is_some_and(|at| self.read_after_continue(*giver, at)) =>
                        {
                            StepOutputProblem::MayHaveFailed {
                                reader: reader.to_owned(),
                                expression: expression.to_owned(),
                                step: def.name().to_owned(),
                            }
                        }
                        _ => continue,
                    }
                }
            };
            push(found, problem);
        }
    }

    fn giver_def(&self, giver: Giver) -> GiverDef<'_> {
        match giver {
            Giver::Node(id) => match &self.node(id).kind {
                NodeKind::Step(step) => GiverDef::Step(step),
                NodeKind::LoopCheck(region) => match &self.region(*region).kind {
                    RegionKind::Loop { def, .. } => GiverDef::Loop(def),
                    RegionKind::Composite { .. } | RegionKind::Handler { .. } => {
                        unreachable!("a loop's check is in its loop")
                    }
                },
            },
            Giver::Region(region) => match &self.region(region).kind {
                RegionKind::Composite { step, composite } => {
                    GiverDef::Composite { step, composite }
                }
                RegionKind::Loop { .. } => unreachable!("a loop gives as its check"),
                RegionKind::Handler { .. } => unreachable!("a handler gives nothing itself"),
            },
        }
    }

    /// Whether a run can read at `at` after `giver` failed and its `on_failure:` went on with
    /// `then: continue`, out of a block that isn't a loop's own steps, where a failure goes on
    /// anyway. The handler's own steps read what failed, which is what they're for.
    fn read_after_continue(&self, giver: Giver, at: ReadAt) -> bool {
        let handles = match giver {
            Giver::Node(node) => match self.node(node).kind {
                NodeKind::Step(_) => Handles::Node(node),
                NodeKind::LoopCheck(region) => Handles::Region(region),
            },
            Giver::Region(region) => Handles::Region(region),
        };
        let Some(handler) = self.handler_of(handles) else {
            return false;
        };
        let region = self.region(handler);
        let in_attempt = region
            .parent
            .is_some_and(|parent| matches!(self.region(parent).kind, RegionKind::Loop { .. }));
        if in_attempt
            || !matches!(
                region.kind,
                RegionKind::Handler {
                    then: HandlerThen::Continue,
                    ..
                }
            )
        {
            return false;
        }
        let starts: Vec<NodeId> = (0..self.nodes.len())
            .map(NodeId)
            .filter(|&node| self.node(node).region == Some(handler))
            .collect();
        let (reached, succeeds) = self.reach_from(starts, |_, _| false);
        match at {
            ReadAt::Node(node) => !self.is_in(node, handler) && reached.contains(&node),
            ReadAt::End => succeeds,
        }
    }

    /// Whether `giver` has always given its outputs by the time a run reads at `at`: every way a
    /// run reaches `at` passes it (for a composite, comes out of it) first.
    fn runs_before(&self, giver: Giver, at: ReadAt) -> bool {
        let (reached, succeeds) = match giver {
            Giver::Node(node) => {
                if at == ReadAt::Node(node) {
                    return false;
                }
                if self.entry == Some(node) {
                    return true;
                }
                self.reach(|_, edge| edge.to == EdgeTarget::Node(node))
            }
            Giver::Region(region) => self.reach(|from, edge| {
                self.is_in(from, region)
                    && !matches!(edge.to, EdgeTarget::Node(to) if self.is_in(to, region))
            }),
        };
        match at {
            ReadAt::Node(node) => !reached.contains(&node),
            ReadAt::End => !succeeds,
        }
    }
}

fn push(found: &mut Vec<StepOutputProblem>, problem: StepOutputProblem) {
    if !found.contains(&problem) {
        found.push(problem);
    }
}
