//! Keeps text no workflow author wrote out of the commands shell steps hand to `/bin/sh`.
//!
//! A shell step's `command:` is rendered and then run with `/bin/sh -c`, so whatever a `{{ }}`
//! expression puts into it becomes shell code. The run's prompt carries the issue's text when the
//! run is for an issue, and step outputs carry whatever agents and commands printed, so neither
//! may appear in a command, not even after passing through a composite's `with:`. A step hands
//! such text to its command through `env:` instead, and the command reads it as data from a
//! quoted variable (`"$PROMPT"`). A workflow's inputs of type `issue` carry the issue's text
//! too, so they count as the prompt does.

use std::collections::BTreeMap;

use thiserror::Error;

use crate::{
    definitions::{BrukCatalog, WorkflowDef, WorkflowNodeDef},
    step_context::{TemplateRef, is_untrusted_run_input, template_expressions},
};

/// A shell step that can't run safely as written.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ShellStepProblem {
    /// Its command takes text that no workflow author wrote.
    #[error(
        "shell step '{step}' puts untrusted text into its command with '{{{{ {expression} }}}}'{via}: pass it through the step's env: and use the quoted variable (\"$NAME\") in the command instead",
        via = .given.as_ref().map(|given| format!(", which is given '{{{{ {given} }}}}'")).unwrap_or_default()
    )]
    UntrustedCommandText {
        /// The step's id, after the ids of the composite steps leading to it (`outer → inner`).
        step: String,
        /// The expression in the command, as written.
        expression: String,
        /// When the text comes in through a composite input: the untrusted expression the
        /// outermost composite step passes in its `with:`.
        given: Option<String>,
    },
    /// One of its `env:` names isn't a name the shell can read.
    #[error(
        "shell step '{step}' has env name '{name}', which the shell can't read: use letters, digits and '_', not starting with a digit"
    )]
    InvalidEnvName {
        /// The step's id, after the ids of the composite steps leading to it.
        step: String,
        name: String,
    },
}

/// The problems with the shell steps in `nodes`, inside loops too, read on their own: composites
/// they use aren't looked into. Each step reports at most one untrusted expression.
pub fn shell_step_problems(nodes: &[WorkflowNodeDef]) -> Vec<ShellStepProblem> {
    let mut walk = Walk::new(None, Vec::new());
    walk.nodes(nodes, &BTreeMap::new());
    walk.problems
}

/// The problems with the shell steps `nodes` run, inside loops and the composites they use too,
/// following what each composite step passes in its `with:`.
pub fn shell_step_problems_with_catalog(
    nodes: &[WorkflowNodeDef],
    catalog: &BrukCatalog,
) -> Vec<ShellStepProblem> {
    let mut walk = Walk::new(Some(catalog), Vec::new());
    walk.nodes(nodes, &BTreeMap::new());
    walk.problems
}

/// The problems with the shell steps of `workflow`, whose inputs of type `issue` hold untrusted
/// text as the prompt does: read on their own, or following the composites they use when
/// `catalog` is given.
pub fn workflow_shell_step_problems(
    workflow: &WorkflowDef,
    catalog: Option<&BrukCatalog>,
) -> Vec<ShellStepProblem> {
    let mut walk = Walk::new(catalog, workflow.issue_inputs());
    walk.nodes(&workflow.nodes, &BTreeMap::new());
    walk.problems
}

/// Whether `name` is a name the shell can read as a variable.
pub fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

/// The inputs of a composite that hold untrusted text, each with the untrusted expression its
/// outermost caller passed for it.
type UntrustedInputs = BTreeMap<String, String>;

struct Walk<'a> {
    catalog: Option<&'a BrukCatalog>,
    /// The workflow's inputs of type `issue`, which its own steps read as untrusted text; a
    /// composite's steps read only the composite's inputs.
    issue_inputs: Vec<String>,
    /// Ids of the composite steps leading to the nodes being read.
    step_path: Vec<String>,
    /// Canonical ids of the composites being read, so a composite that uses itself ends the walk
    /// (the runner refuses such a workflow on its own).
    composites: Vec<String>,
    problems: Vec<ShellStepProblem>,
}

impl<'a> Walk<'a> {
    fn new(catalog: Option<&'a BrukCatalog>, issue_inputs: Vec<String>) -> Self {
        Self {
            catalog,
            issue_inputs,
            step_path: Vec::new(),
            composites: Vec::new(),
            problems: Vec::new(),
        }
    }

    fn nodes(&mut self, nodes: &[WorkflowNodeDef], untrusted: &UntrustedInputs) {
        for node in nodes {
            match node {
                WorkflowNodeDef::ShellCommand(step) => {
                    let issue_inputs = self.issue_inputs_here();
                    if let Some((expression, source)) = template_expressions(&step.command)
                        .find_map(|expr| {
                            untrusted_source(expr, untrusted, issue_inputs).map(|src| (expr, src))
                        })
                    {
                        self.problems.push(ShellStepProblem::UntrustedCommandText {
                            step: self.step_label(&step.id),
                            expression: expression.to_owned(),
                            given: match source {
                                Untrusted::Itself => None,
                                Untrusted::Given(given) => Some(given.to_owned()),
                            },
                        });
                    }
                    for name in step.env.keys().filter(|name| !is_valid_env_name(name)) {
                        self.problems.push(ShellStepProblem::InvalidEnvName {
                            step: self.step_label(&step.id),
                            name: name.clone(),
                        });
                    }
                }
                WorkflowNodeDef::Loop(_)
                | WorkflowNodeDef::Branch(_)
                | WorkflowNodeDef::Parallel(_) => {
                    for list in node.inner_step_lists() {
                        self.nodes(list, untrusted);
                    }
                }
                WorkflowNodeDef::Composite(step) => 'composite: {
                    // A composite that isn't in the catalog fails the run when it's reached.
                    let Some(composite) = self
                        .catalog
                        .and_then(|catalog| catalog.resolve_composite(&step.uses))
                    else {
                        break 'composite;
                    };
                    let canonical = composite.canonical_id();
                    if self.composites.contains(&canonical) {
                        break 'composite;
                    }
                    // The runner renders each `with:` value in the caller's context into the
                    // composite's input of that name.
                    let issue_inputs = self.issue_inputs_here();
                    let inputs: UntrustedInputs = step
                        .with
                        .iter()
                        .filter_map(|(key, value)| {
                            template_expressions(value).find_map(|expr| {
                                let given = match untrusted_source(expr, untrusted, issue_inputs)? {
                                    Untrusted::Itself => expr,
                                    Untrusted::Given(given) => given,
                                };
                                Some((key.clone(), given.to_owned()))
                            })
                        })
                        .collect();
                    self.composites.push(canonical);
                    self.step_path.push(step.id.clone());
                    self.nodes(&composite.nodes, &inputs);
                    self.step_path.pop();
                    self.composites.pop();
                }
                // A module step's `with:` reaches its module as data, never a shell.
                WorkflowNodeDef::AgentTask(_)
                | WorkflowNodeDef::ApprovalGate(_)
                | WorkflowNodeDef::CommentOnIssue(_)
                | WorkflowNodeDef::SetIssueStatus(_)
                | WorkflowNodeDef::OpenPullRequest(_)
                | WorkflowNodeDef::Fail(_)
                | WorkflowNodeDef::ModuleStep(_) => {}
            }
            // A handler's steps (`on_failure:`, or a parallel block's `pick:` or
            // `on_merge_conflict:`) render in the scope of what they handle.
            for list in node.handler_step_lists() {
                self.nodes(list, untrusted);
            }
        }
    }

    /// The issue inputs the nodes being read can read: the workflow's, outside composites.
    fn issue_inputs_here(&self) -> &[String] {
        if self.composites.is_empty() {
            &self.issue_inputs
        } else {
            &[]
        }
    }

    fn step_label(&self, step_id: &str) -> String {
        self.step_path
            .iter()
            .map(String::as_str)
            .chain([step_id])
            .collect::<Vec<_>>()
            .join(" → ")
    }
}

/// Where the untrusted text an expression brings in comes from.
enum Untrusted<'a> {
    /// The expression reads it itself.
    Itself,
    /// It reads a composite input that the outermost caller passed this untrusted expression.
    Given(&'a str),
}

/// Whether the expression `expr` brings in untrusted text, and from where. `issue_inputs` are
/// the inputs of type `issue` it can read.
fn untrusted_source<'a>(
    expr: &str,
    untrusted: &'a UntrustedInputs,
    issue_inputs: &[String],
) -> Option<Untrusted<'a>> {
    let reads_issue = |key: &str| {
        issue_inputs.iter().any(|name| {
            key == name
                || key
                    .strip_prefix(name.as_str())
                    .is_some_and(|rest| rest.starts_with('.'))
        })
    };
    match TemplateRef::parse(expr) {
        TemplateRef::StepOutput(_) | TemplateRef::LoopPrevious(_) => Some(Untrusted::Itself),
        TemplateRef::Input(key) if is_untrusted_run_input(key) || reads_issue(key) => {
            Some(Untrusted::Itself)
        }
        TemplateRef::Input(key) => untrusted.get(key).map(|given| Untrusted::Given(given)),
        TemplateRef::LoopAttempt => None,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::definitions::{
        BRUK_CONFIG_DIR, CaseWhen, CommentOnIssueStepDef, CompositeStepDef, FailureHandlerDef,
        LoopNodeDef, ShellCommandStepDef,
    };
    use factory_types::{LoopRepeatMode, LoopWaitBetween};

    fn shell(id: &str, command: &str) -> WorkflowNodeDef {
        shell_with_env(id, command, &[])
    }

    fn shell_with_env(id: &str, command: &str, env: &[(&str, &str)]) -> WorkflowNodeDef {
        WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
            id: id.to_owned(),
            name: id.to_owned(),
            command: command.to_owned(),
            env: env
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            on_failure: None,
            writes: None,
        })
    }

    fn composite(id: &str, uses: &str, with: &[(&str, &str)]) -> WorkflowNodeDef {
        WorkflowNodeDef::Composite(CompositeStepDef {
            id: id.to_owned(),
            name: id.to_owned(),
            uses: uses.to_owned(),
            with: with
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            on_failure: None,
        })
    }

    fn untrusted(step: &str, expression: &str, given: Option<&str>) -> ShellStepProblem {
        ShellStepProblem::UntrustedCommandText {
            step: step.to_owned(),
            expression: expression.to_owned(),
            given: given.map(str::to_owned),
        }
    }

    #[test]
    fn a_command_cannot_take_the_prompt_the_issue_or_any_step_output() {
        for (command, expression) in [
            ("echo {{ inputs.prompt }}", "inputs.prompt"),
            ("echo {{prompt}}", "prompt"),
            ("echo {{ inputs. prompt }}", "inputs. prompt"),
            ("echo {{ inputs.issue }}", "inputs.issue"),
            ("echo {{ inputs.issue.number }}", "inputs.issue.number"),
            ("echo {{ issue.number }}", "issue.number"),
            ("echo {{ issue.title }}", "issue.title"),
            ("echo {{ inputs.run.title }}", "inputs.run.title"),
            ("echo {{ run.title }}", "run.title"),
            ("echo {{ steps.plan.output }}", "steps.plan.output"),
            ("echo {{steps.run_tests.stderr}}", "steps.run_tests.stderr"),
            (
                "echo {{ loop.previous.run_tests.stdout }}",
                "loop.previous.run_tests.stdout",
            ),
            (
                "echo {{ loop.attempt }} {{ inputs.prompt }} {{ steps.a.output }}",
                "inputs.prompt",
            ),
        ] {
            assert_eq!(
                shell_step_problems(&[shell("run", command)]),
                [untrusted("run", expression, None)],
                "{command}"
            );
        }
    }

    #[test]
    fn a_command_can_take_what_the_workflow_author_wrote() {
        for command in [
            "cargo test --workspace",
            "{{ inputs.test_command }}",
            "{{ test_command }}",
            "echo attempt {{ loop.attempt }}",
            "printf '%s' \"$PROMPT\"",
            // An unclosed `{{` is left as it is when the command is rendered.
            "echo {{ inputs.prompt",
            // Rendering looks this up as an input named `inputs .prompt`, which no run has.
            "echo {{ inputs .prompt }}",
        ] {
            assert_eq!(
                shell_step_problems(&[shell("run", command)]),
                [],
                "{command}"
            );
        }
    }

    #[test]
    fn untrusted_text_may_reach_a_command_through_env() {
        let step = shell_with_env(
            "run",
            "printf '%s %s' \"$PROMPT\" \"$PLAN\"",
            &[
                ("PROMPT", "{{ inputs.prompt }}"),
                ("PLAN", "{{ steps.plan.output }}"),
            ],
        );
        assert_eq!(shell_step_problems(&[step]), []);
    }

    #[test]
    fn env_names_must_be_names_the_shell_can_read() {
        let step = shell_with_env(
            "run",
            "true",
            &[
                ("GOOD_1", "x"),
                ("_private", "x"),
                ("lower", "x"),
                ("1BAD", "x"),
                ("BAD-NAME", "x"),
                ("A=B", "x"),
                ("", "x"),
            ],
        );
        let names: Vec<String> = shell_step_problems(&[step])
            .into_iter()
            .map(|problem| match problem {
                ShellStepProblem::InvalidEnvName { step, name } => {
                    assert_eq!(step, "run");
                    name
                }
                other => panic!("expected an env name problem, got {other:?}"),
            })
            .collect();
        assert_eq!(names, ["", "1BAD", "A=B", "BAD-NAME"]);
    }

    #[test]
    fn steps_inside_loops_and_on_failure_handlers_are_read_too() {
        let nodes = [WorkflowNodeDef::Loop(LoopNodeDef {
            id: "fix_loop".to_owned(),
            name: "Fix loop".to_owned(),
            repeat: LoopRepeatMode::UntilCheckPasses,
            max_attempts: 3,
            wait_between: LoopWaitBetween::None,
            pass_previous_outputs: true,
            discard_file_changes: false,
            stop_conditions: CaseWhen::default(),
            exit_conditions: Vec::new(),
            steps: vec![
                shell("run", "cargo test"),
                WorkflowNodeDef::CommentOnIssue(CommentOnIssueStepDef {
                    id: "note".to_owned(),
                    name: "Note".to_owned(),
                    body: "{{ steps.run.stdout }}".to_owned(),
                    on_failure: None,
                }),
                shell("retry", "echo {{ loop.previous.run.stdout }}"),
            ],
            on_failure: Some(FailureHandlerDef {
                steps: vec![shell("report", "echo {{ steps.run.stderr }}")],
                then: None,
            }),
        })];
        assert_eq!(
            shell_step_problems(&nodes),
            [
                untrusted("retry", "loop.previous.run.stdout", None),
                untrusted("report", "steps.run.stderr", None),
            ]
        );
    }

    #[test]
    fn untrusted_text_passed_to_a_composite_cannot_reach_its_commands() {
        let catalog = BrukCatalog::builtin_only();
        let nodes = [composite(
            "fix",
            "fix-until-tests-pass",
            &[
                ("plan", "{{ steps.plan.output }}"),
                ("test_command", "{{ inputs.prompt }}"),
            ],
        )];

        // Read on its own the workflow has no shell step: the command is in the composite.
        assert_eq!(shell_step_problems(&nodes), []);
        let problems = shell_step_problems_with_catalog(&nodes, &catalog);
        assert_eq!(
            problems,
            [untrusted(
                "fix → run_tests",
                "inputs.test_command",
                Some("inputs.prompt")
            )]
        );
        assert_eq!(
            problems[0].to_string(),
            "shell step 'fix → run_tests' puts untrusted text into its command with \
             '{{ inputs.test_command }}', which is given '{{ inputs.prompt }}': pass it through \
             the step's env: and use the quoted variable (\"$NAME\") in the command instead"
        );
    }

    #[test]
    fn a_composite_given_only_what_the_workflow_author_wrote_is_fine() {
        let catalog = BrukCatalog::builtin_only();
        for workflow in catalog.effective_workflows() {
            assert_eq!(
                shell_step_problems_with_catalog(&workflow.nodes, &catalog),
                [],
                "{}",
                workflow.id
            );
        }
        // The plan comes from an agent, but only an agent step reads it.
        let nodes = [composite(
            "fix",
            "fix-until-tests-pass",
            &[
                ("plan", "{{ steps.plan.output }}"),
                ("test_command", "make check"),
            ],
        )];
        assert_eq!(shell_step_problems_with_catalog(&nodes, &catalog), []);
    }

    #[test]
    fn untrusted_text_is_followed_through_nested_composites() {
        let temp = TempDir::new().unwrap();
        let composites = temp.path().join(BRUK_CONFIG_DIR).join("composites");
        fs::create_dir_all(&composites).unwrap();
        // Hands its own input, by its bare name, to the built-in composite's shell command.
        fs::write(
            composites.join("wrap.yaml"),
            "id: wrap\nname: Wrap\ninputs:\n  cmd:\n    type: string\nsteps:\n  - kind: composite\n    id: fix\n    name: Fix\n    uses: fix-until-tests-pass\n    with:\n      plan: Fix it\n      test_command: \"{{ cmd }}\"\n",
        )
        .unwrap();
        let catalog = BrukCatalog::load_for_project(temp.path());
        assert_eq!(catalog.load_diagnostics, []);

        let nodes = [composite(
            "outer",
            "wrap",
            &[("cmd", "{{ steps.plan.output }}")],
        )];
        assert_eq!(
            shell_step_problems_with_catalog(&nodes, &catalog),
            [untrusted(
                "outer → fix → run_tests",
                "inputs.test_command",
                Some("steps.plan.output")
            )]
        );
        let trusted = [composite("outer", "wrap", &[("cmd", "make check")])];
        assert_eq!(shell_step_problems_with_catalog(&trusted, &catalog), []);
    }

    #[test]
    fn reading_a_composite_that_uses_itself_ends() {
        // The runner refuses to run such a workflow for the cycle before it reads shell steps.
        let temp = TempDir::new().unwrap();
        let composites = temp.path().join(BRUK_CONFIG_DIR).join("composites");
        fs::create_dir_all(&composites).unwrap();
        fs::write(
            composites.join("again.yaml"),
            "id: again\nname: Again\nsteps:\n  - kind: shell_command\n    id: run\n    name: Run\n    command: \"{{ inputs.cmd }}\"\n  - kind: composite\n    id: recurse\n    name: Recurse\n    uses: again\n    with:\n      cmd: \"{{ steps.run.stdout }}\"\n",
        )
        .unwrap();
        let catalog = BrukCatalog::load_for_project(temp.path());

        let nodes = [composite("outer", "again", &[("cmd", "true")])];
        assert_eq!(shell_step_problems_with_catalog(&nodes, &catalog), []);
    }
}
