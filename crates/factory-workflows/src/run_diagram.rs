//! A run's path over its workflow's diagram (BRUK-168): the step of the run each step of the
//! diagram shows, and the attempts each loop has started, worked out from the run's steps as its
//! events left them. A step the run skipped, in a case of a branch it didn't take (BRUK-173),
//! shows as skipped. The steps of a parallel block's lanes run at once (BRUK-175), so a step of
//! one lane coming after a step of another says nothing about attempts. A run's view is rebuilt
//! from the same events after Bruk restarts, so its path is too.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use crate::graph::{BlockKind, DiagramBlock, DiagramItem};
use crate::node_path::NodePath;
use crate::workflow_run::{RunStepDetail, RunStepStatus, WorkflowRunViewData};

/// Where a run has been on its diagram ([`WorkflowRunViewData::path_over_diagram`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunPath {
    steps: BTreeMap<NodePath, usize>,
    loops: BTreeMap<NodePath, LoopAttempts>,
}

impl RunPath {
    /// The step of the run (its place among the view's steps) that the diagram's step at `path`
    /// shows: in a loop, its run in the attempt the loop shows. `None` when the run hasn't come to
    /// it, or not in that attempt.
    pub fn step(&self, path: &NodePath) -> Option<usize> {
        self.steps.get(path).copied()
    }

    /// The attempts the loop at `path` has started; `None` before it starts.
    pub fn attempts(&self, path: &NodePath) -> Option<&LoopAttempts> {
        self.loops.get(path)
    }
}

/// The attempts a loop of a run has started, and the one its block shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopAttempts {
    /// For each attempt, oldest first, the step of the run picking it selects: the selected step's
    /// run in that attempt, or the attempt's first step.
    pub picks: Vec<usize>,
    /// The attempt the block shows, from 0: the selected step's, or else the latest.
    pub shown: usize,
}

impl WorkflowRunViewData {
    /// The run's path over its diagram, with `selected` the step selected in the run view: each
    /// step of the diagram shows the last run of it there is, and a loop the attempt the selected
    /// step is in, or its latest. A loop's attempts are its steps' runs split where one of its
    /// steps comes again, or comes before the one that ran last.
    ///
    /// A run an older Bruk saved has no diagram, and its path is empty.
    pub fn path_over_diagram(&self, selected: usize) -> RunPath {
        let mut placer = Placer {
            steps: &self.steps,
            selected,
            path: RunPath::default(),
        };
        let all: Vec<usize> = (0..self.steps.len()).collect();
        placer.place(&self.diagram.items, &all);
        placer.path
    }
}

struct Placer<'r> {
    steps: &'r [RunStepDetail],
    selected: usize,
    path: RunPath,
}

impl Placer<'_> {
    /// Places the run's steps `window` (their places among the view's steps, in the order they
    /// started) over `items`, and over each one's `on_failure:` steps (BRUK-170), which are beside
    /// it, in the block it is in.
    fn place(&mut self, items: &[DiagramItem], window: &[usize]) {
        for item in items {
            match item {
                DiagramItem::Step(step) => {
                    if let Some(&at) = window
                        .iter()
                        .rev()
                        .find(|&&index| self.steps[index].node_path == step.path)
                    {
                        self.path.steps.insert(step.path.clone(), at);
                    }
                }
                DiagramItem::Block(block) => {
                    let inside: Vec<usize> = window
                        .iter()
                        .copied()
                        .filter(|&index| self.steps[index].node_path.is_within(&block.path))
                        .collect();
                    self.block(block, &inside);
                }
            }
            if let Some(handler) = item.on_failure() {
                self.place(&handler.steps, window);
            }
        }
    }

    fn block(&mut self, block: &DiagramBlock, body: &[usize]) {
        // A parallel block's `pick:` (BRUK-178) and `on_merge_conflict:` steps (BRUK-177) are
        // inside it, under its lanes.
        self.place(&block.pick, body);
        self.place(&block.on_merge_conflict, body);
        // A loop in a case the run didn't take never starts: its steps show as skipped.
        let started = body.iter().any(|&index| {
            !matches!(
                self.steps[index].status,
                RunStepStatus::Queued | RunStepStatus::Skipped
            )
        });
        let attempts = match block.kind {
            BlockKind::Loop { .. } if started => {
                let row = block.rows.first().map_or(&[][..], Vec::as_slice);
                split_attempts(row, body, self.steps)
            }
            // A loop that hasn't started shows the steps the run plans, as any block does.
            _ => Vec::new(),
        };
        if attempts.is_empty() {
            for row in &block.rows {
                self.place(row, body);
            }
            return;
        }

        let shown = attempts
            .iter()
            .position(|attempt| attempt.contains(&self.selected))
            .unwrap_or(attempts.len() - 1);
        let selected_path = self.steps.get(self.selected).map(|step| &step.node_path);
        let picks = attempts
            .iter()
            .map(|attempt| {
                selected_path
                    .and_then(|path| {
                        attempt
                            .iter()
                            .copied()
                            .find(|&index| self.steps[index].node_path == *path)
                    })
                    .unwrap_or(attempt[0])
            })
            .collect();
        self.path
            .loops
            .insert(block.path.clone(), LoopAttempts { picks, shown });
        for row in &block.rows {
            self.place(row, &attempts[shown]);
        }
    }
}

/// The runs `body` of the steps of a loop whose steps are `row`, split into its attempts, oldest
/// first: an attempt ends where one of its steps comes again, or one comes that is before the
/// one that ran last. The steps of a loop inside it can come again in one attempt; the steps of a
/// composite or a branch's case inside it count as where they are in it, and a step's or block's
/// `on_failure:` steps as right after it. A step a branch skipped counts as where the branch is,
/// which skips them all before its case's steps run (BRUK-173). The steps of different lanes of a
/// parallel block come in no order (BRUK-175): one is neither before nor after another.
fn split_attempts(row: &[DiagramItem], body: &[usize], steps: &[RunStepDetail]) -> Vec<Vec<usize>> {
    let mut attempts: Vec<Vec<usize>> = Vec::new();
    let mut last: Option<Vec<Place>> = None;
    let mut seen: BTreeSet<&NodePath> = BTreeSet::new();
    for &index in body {
        let step = &steps[index];
        let (at, skipped) = match (&step.skipped_by, step.status) {
            (Some(branch), RunStepStatus::Skipped) => (branch, true),
            _ => (&step.node_path, false),
        };
        let Some((place, repeats)) = place_in(row, at) else {
            continue;
        };
        let repeats = repeats || skipped;
        let again = match &last {
            None => true,
            Some(last) => {
                compare(&place, last) == Some(Ordering::Less)
                    || (!repeats && (place == *last || seen.contains(at)))
            }
        };
        if again {
            attempts.push(Vec::new());
            seen.clear();
        }
        if let Some(attempt) = attempts.last_mut() {
            attempt.push(index);
        }
        seen.insert(at);
        last = Some(place);
    }
    attempts
}

/// One level of where a step is among a loop's steps ([`place_in`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Its place among the items or the rows there.
    At(usize),
    /// The lane of a parallel block it is in, which comes neither before nor after another.
    Lane(usize),
}

/// How `a` and `b` come, level by level; `None` when they're in different lanes of a parallel
/// block, which come in no order. What comes after a block's lanes (its `pick:`,
/// `on_merge_conflict:` or `on_failure:` steps) comes after each of them.
fn compare(a: &[Place], b: &[Place]) -> Option<Ordering> {
    for (a, b) in a.iter().zip(b) {
        match (a, b) {
            (Place::At(a), Place::At(b)) if a != b => return Some(a.cmp(b)),
            (Place::Lane(a), Place::Lane(b)) if a != b => return None,
            (Place::Lane(_), Place::At(_)) => return Some(Ordering::Less),
            (Place::At(_), Place::Lane(_)) => return Some(Ordering::Greater),
            _ => {}
        }
    }
    Some(a.len().cmp(&b.len()))
}

/// Where the step (or the branch) at `path` is among `items`: its place at each level down to it,
/// and whether it can come again there, being in a loop inside them. `None` when it isn't among
/// them.
fn place_in(items: &[DiagramItem], path: &NodePath) -> Option<(Vec<Place>, bool)> {
    items.iter().enumerate().find_map(|(at, item)| {
        let own = match item {
            DiagramItem::Step(step) => (step.path == *path).then(|| (vec![Place::At(at)], false)),
            DiagramItem::Block(block) if block.path == *path => Some((vec![Place::At(at)], false)),
            DiagramItem::Block(block) if path.is_within(&block.path) => match block.kind {
                BlockKind::Loop { .. } => Some((vec![Place::At(at)], true)),
                BlockKind::Composite { .. }
                | BlockKind::Branch { .. }
                | BlockKind::Parallel { .. } => {
                    let lanes = matches!(block.kind, BlockKind::Parallel { .. });
                    let in_rows = block.rows.iter().enumerate().find_map(|(row, items)| {
                        let (inner, repeats) = place_in(items, path)?;
                        let row = if lanes {
                            Place::Lane(row)
                        } else {
                            Place::At(row)
                        };
                        let mut place = vec![Place::At(at), row];
                        place.extend(inner);
                        Some((place, repeats))
                    });
                    // A parallel block's `pick:` steps come after its lanes, and its
                    // `on_merge_conflict:` steps after those.
                    in_rows.or_else(|| {
                        let after_rows = block.rows.len();
                        let handlers = [
                            (&block.pick, after_rows),
                            (
                                &block.on_merge_conflict,
                                after_rows + usize::from(!block.pick.is_empty()),
                            ),
                        ];
                        handlers.into_iter().find_map(|(steps, after)| {
                            let (inner, repeats) = place_in(steps, path)?;
                            let mut place = vec![Place::At(at), Place::At(after)];
                            place.extend(inner);
                            Some((place, repeats))
                        })
                    })
                }
            },
            DiagramItem::Block(_) => None,
        };
        own.or_else(|| {
            let (inner, repeats) = place_in(&item.on_failure()?.steps, path)?;
            // After the step, or after the block's rows and its `pick:` and `on_merge_conflict:`
            // steps.
            let after = match item {
                DiagramItem::Step(_) => 0,
                DiagramItem::Block(block) => {
                    block.rows.len()
                        + usize::from(!block.pick.is_empty())
                        + usize::from(!block.on_merge_conflict.is_empty())
                }
            };
            let mut place = vec![Place::At(at), Place::At(after)];
            place.extend(inner);
            Some((place, repeats))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::definitions::{BrukCatalog, WorkflowDef};
    use crate::graph::WorkflowGraph;
    use crate::workflow_run::RunStepDetail;

    use RunStepStatus::{Done, Failed, Queued, Running, Skipped};

    /// A run's view of the workflow `yaml`, compiled with Bruk's built-in composites, with
    /// `steps` as the run's steps: each by its path and how it went, in the order they started.
    fn run_of(yaml: &str, steps: &[(&str, RunStepStatus)]) -> WorkflowRunViewData {
        let workflow: WorkflowDef = serde_saphyr::from_str(yaml).expect("a workflow");
        let catalog = BrukCatalog::builtin_only();
        let mut view = WorkflowRunViewData::starting("app", "Wf", 1);
        view.diagram = WorkflowGraph::compile(&workflow, &catalog).diagram();
        view.steps = steps
            .iter()
            .enumerate()
            .map(|(index, (path, status))| RunStepDetail {
                number: index + 1,
                node_path: path.parse().expect("a node path"),
                status: *status,
                ..RunStepDetail::default()
            })
            .collect();
        view
    }

    fn path(text: &str) -> NodePath {
        text.parse().expect("a node path")
    }

    /// Each of `paths` with the step of the run it shows.
    fn shows<'p>(run_path: &RunPath, paths: &[&'p str]) -> Vec<(&'p str, Option<usize>)> {
        paths
            .iter()
            .map(|text| (*text, run_path.step(&path(text))))
            .collect()
    }

    const LOOP: &str = "id: wf
name: Wf
steps:
  - { kind: shell_command, id: first, name: First, command: \"true\" }
  - kind: loop
    id: fix
    name: Fix
    steps:
      - { kind: agent_task, id: patch, name: Patch }
      - { kind: shell_command, id: test, name: Test, command: cargo test }
    on_failure:
      steps:
        - { kind: comment_on_issue, id: report, name: Report, body: Ran out }
  - { kind: shell_command, id: last, name: Last, command: \"true\" }
";

    /// Before a loop starts, its block has no attempt, and its steps show the steps the run plans,
    /// as every other step does.
    #[test]
    fn before_a_loop_starts_its_steps_show_what_the_run_plans() {
        let run = run_of(
            LOOP,
            &[
                ("first", Running),
                ("fix/patch", Queued),
                ("fix/test", Queued),
                ("last", Queued),
            ],
        );
        let run_path = run.path_over_diagram(0);
        assert_eq!(
            shows(
                &run_path,
                &["first", "fix/patch", "fix/test", "report", "last"]
            ),
            [
                ("first", Some(0)),
                ("fix/patch", Some(1)),
                ("fix/test", Some(2)),
                ("report", None),
                ("last", Some(3)),
            ]
        );
        assert_eq!(run_path.attempts(&path("fix")), None);
    }

    /// A loop shows its latest attempt, the steps it hasn't run yet in it as not started, or the
    /// attempt of the selected step; picking an attempt selects the selected step's run in it, or
    /// else its first step's. The step after the loop, whose planned place the second attempt
    /// took, hasn't started.
    #[test]
    fn a_loop_shows_its_latest_attempt_or_the_selected_steps() {
        let run = run_of(
            LOOP,
            &[
                ("first", Done),
                ("fix/patch", Done),
                ("fix/test", Failed),
                ("fix/patch", Running),
            ],
        );
        let latest = run.path_over_diagram(3);
        assert_eq!(
            shows(&latest, &["first", "fix/patch", "fix/test", "last"]),
            [
                ("first", Some(0)),
                ("fix/patch", Some(3)),
                ("fix/test", None),
                ("last", None),
            ]
        );
        assert_eq!(
            latest.attempts(&path("fix")),
            Some(&LoopAttempts {
                picks: vec![1, 3],
                shown: 1,
            })
        );

        let first_attempt = run.path_over_diagram(2);
        assert_eq!(
            shows(&first_attempt, &["fix/patch", "fix/test"]),
            [("fix/patch", Some(1)), ("fix/test", Some(2))]
        );
        assert_eq!(
            first_attempt.attempts(&path("fix")),
            Some(&LoopAttempts {
                picks: vec![2, 3],
                shown: 0,
            })
        );

        // A step outside the loop selected, the loop shows its latest attempt.
        assert_eq!(
            run.path_over_diagram(0).attempts(&path("fix")),
            Some(&LoopAttempts {
                picks: vec![1, 3],
                shown: 1,
            })
        );
    }

    /// A loop's `on_failure:` steps are beside it, not in its attempts (BRUK-170): they show
    /// whichever attempt the loop does, and the run that failed after them never reached the last
    /// step.
    #[test]
    fn a_loops_on_failure_steps_show_beside_its_attempts() {
        let run = run_of(
            LOOP,
            &[
                ("first", Done),
                ("fix/patch", Done),
                ("fix/test", Failed),
                ("fix/patch", Done),
                ("fix/test", Failed),
                ("fix/patch", Done),
                ("fix/test", Failed),
                ("report", Done),
            ],
        );
        for selected in [1, 7] {
            let run_path = run.path_over_diagram(selected);
            assert_eq!(
                shows(&run_path, &["report", "last"]),
                [("report", Some(7)), ("last", None)]
            );
            assert_eq!(
                run_path.attempts(&path("fix")).map(|a| a.picks.clone()),
                Some(vec![1, 3, 5])
            );
        }
        assert_eq!(
            run.path_over_diagram(1)
                .attempts(&path("fix"))
                .unwrap()
                .shown,
            0
        );
        assert_eq!(
            run.path_over_diagram(7)
                .attempts(&path("fix"))
                .unwrap()
                .shown,
            2
        );
    }

    /// A step's `on_failure:` steps are beside it (BRUK-170): in a loop, they are part of the
    /// attempt of the step they handle, right after it.
    #[test]
    fn a_steps_on_failure_steps_show_in_the_attempt_of_the_step_they_handle() {
        let run = run_of(
            "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    steps:
      - { kind: agent_task, id: patch, name: Patch }
      - kind: shell_command
        id: test
        name: Test
        command: cargo test
        on_failure:
          steps:
            - { kind: shell_command, id: tidy, name: Tidy, command: \"true\" }
  - { kind: shell_command, id: last, name: Last, command: \"true\" }
",
            &[
                ("fix/patch", Done),
                ("fix/test", Failed),
                ("fix/tidy", Done),
                ("fix/patch", Done),
                ("fix/test", Done),
                ("last", Running),
            ],
        );
        let first = run.path_over_diagram(2);
        assert_eq!(
            first.attempts(&path("fix")),
            Some(&LoopAttempts {
                picks: vec![2, 3],
                shown: 0,
            })
        );
        assert_eq!(
            shows(&first, &["fix/patch", "fix/test", "fix/tidy"]),
            [
                ("fix/patch", Some(0)),
                ("fix/test", Some(1)),
                ("fix/tidy", Some(2)),
            ]
        );
        let latest = run.path_over_diagram(5);
        assert_eq!(latest.attempts(&path("fix")).unwrap().shown, 1);
        assert_eq!(
            shows(&latest, &["fix/patch", "fix/test", "fix/tidy", "last"]),
            [
                ("fix/patch", Some(3)),
                ("fix/test", Some(4)),
                ("fix/tidy", None),
                ("last", Some(5)),
            ]
        );
    }

    /// The steps of a composite inside a loop start a new attempt where one of them comes again,
    /// and the steps of a loop inside a loop come again within one attempt of the outer loop.
    #[test]
    fn a_loops_attempts_split_where_its_steps_come_again_through_its_blocks() {
        let run = run_of(
            "id: wf
name: Wf
steps:
  - kind: loop
    id: outer
    name: Outer
    steps:
      - { kind: composite, id: review, name: Review, uses: review-and-open-pr }
      - kind: loop
        id: inner
        name: Inner
        steps:
          - { kind: shell_command, id: deep, name: Deep, command: \"true\" }
",
            &[
                ("outer/review/review_gate", Done),
                ("outer/review/open_pr", Done),
                ("outer/inner/deep", Failed),
                ("outer/inner/deep", Failed),
                ("outer/review/review_gate", Done),
                ("outer/review/open_pr", Done),
                ("outer/inner/deep", Running),
            ],
        );
        let latest = run.path_over_diagram(6);
        assert_eq!(
            latest.attempts(&path("outer")),
            Some(&LoopAttempts {
                picks: vec![2, 6],
                shown: 1,
            })
        );
        assert_eq!(
            shows(
                &latest,
                &[
                    "outer/review/review_gate",
                    "outer/review/open_pr",
                    "outer/inner/deep"
                ]
            ),
            [
                ("outer/review/review_gate", Some(4)),
                ("outer/review/open_pr", Some(5)),
                ("outer/inner/deep", Some(6)),
            ]
        );
        assert_eq!(
            latest.attempts(&path("outer/inner")),
            Some(&LoopAttempts {
                picks: vec![6],
                shown: 0,
            })
        );

        // In the outer loop's first attempt, the inner loop ran twice.
        let first = run.path_over_diagram(2);
        assert_eq!(first.attempts(&path("outer")).unwrap().shown, 0);
        assert_eq!(
            first.attempts(&path("outer/inner")),
            Some(&LoopAttempts {
                picks: vec![2, 3],
                shown: 0,
            })
        );
        assert_eq!(first.step(&path("outer/inner/deep")), Some(2));
        assert_eq!(first.step(&path("outer/review/open_pr")), Some(1));
    }

    /// A parallel block's `on_merge_conflict:` steps (BRUK-177) are inside it, after its lanes: in
    /// a loop, they're part of the attempt whose lanes conflicted, and the next attempt starts where
    /// a lane's step comes again.
    #[test]
    fn a_blocks_on_merge_conflict_steps_show_in_the_attempt_whose_lanes_conflicted() {
        let run = run_of(
            "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    steps:
      - kind: parallel
        id: checks
        name: Checks
        lanes:
          - id: one
            steps:
              - { kind: shell_command, id: one, name: One, command: \"true\" }
          - id: two
            steps:
              - { kind: shell_command, id: two, name: Two, command: \"true\" }
        on_merge_conflict:
          - { kind: approval_gate, id: resolve, name: Resolve }
      - { kind: agent_task, id: patch, name: Patch }
",
            &[
                ("fix/checks/two/two", Done),
                ("fix/checks/one/one", Done),
                ("fix/checks/resolve", Done),
                ("fix/checks/one/one", Done),
                ("fix/checks/two/two", Done),
                ("fix/patch", Running),
            ],
        );
        let paths = [
            "fix/checks/one/one",
            "fix/checks/two/two",
            "fix/checks/resolve",
        ];
        let first = run.path_over_diagram(2);
        assert_eq!(
            first.attempts(&path("fix")),
            Some(&LoopAttempts {
                picks: vec![2, 3],
                shown: 0,
            })
        );
        assert_eq!(
            shows(&first, &paths),
            [
                ("fix/checks/one/one", Some(1)),
                ("fix/checks/two/two", Some(0)),
                ("fix/checks/resolve", Some(2)),
            ]
        );
        let latest = run.path_over_diagram(5);
        assert_eq!(latest.attempts(&path("fix")).unwrap().shown, 1);
        assert_eq!(
            shows(&latest, &paths),
            [
                ("fix/checks/one/one", Some(3)),
                ("fix/checks/two/two", Some(4)),
                ("fix/checks/resolve", None),
            ]
        );
    }

    /// A `join: pick` block's `pick:` steps (BRUK-178) are inside it, after its lanes: in a loop,
    /// they're part of the attempt whose lanes they chose between.
    #[test]
    fn a_blocks_pick_steps_show_in_the_attempt_whose_lanes_they_chose_between() {
        let run = run_of(
            "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    steps:
      - kind: parallel
        id: attempts
        name: Attempts
        join: pick
        lanes:
          - id: one
            steps:
              - { kind: agent_task, id: one, name: One }
          - id: two
            steps:
              - { kind: agent_task, id: two, name: Two }
        pick:
          - { kind: approval_gate, id: choose, name: Choose, choices: lanes }
      - { kind: shell_command, id: test, name: Test, command: make test }
",
            &[
                ("fix/attempts/two/two", Done),
                ("fix/attempts/one/one", Done),
                ("fix/attempts/choose", Done),
                ("fix/test", Failed),
                ("fix/attempts/one/one", Running),
            ],
        );
        let paths = [
            "fix/attempts/one/one",
            "fix/attempts/two/two",
            "fix/attempts/choose",
            "fix/test",
        ];
        let first = run.path_over_diagram(3);
        assert_eq!(
            shows(&first, &paths),
            [
                ("fix/attempts/one/one", Some(1)),
                ("fix/attempts/two/two", Some(0)),
                ("fix/attempts/choose", Some(2)),
                ("fix/test", Some(3)),
            ]
        );
        let latest = run.path_over_diagram(4);
        assert_eq!(latest.attempts(&path("fix")).unwrap().shown, 1);
        assert_eq!(
            shows(&latest, &paths),
            [
                ("fix/attempts/one/one", Some(4)),
                ("fix/attempts/two/two", None),
                ("fix/attempts/choose", None),
                ("fix/test", None),
            ]
        );
    }

    /// A run an older Bruk saved has no diagram, so there's nothing to lay its steps over.
    #[test]
    fn a_run_without_a_diagram_has_no_path() {
        let mut run = run_of(LOOP, &[("first", Done)]);
        run.diagram = Default::default();
        assert_eq!(run.path_over_diagram(0), RunPath::default());
    }

    const BRANCH_IN_LOOP: &str = "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    steps:
      - { kind: shell_command, id: test, name: Test, command: make test }
      - kind: branch
        id: route
        name: Route
        cases:
          - id: failed
            when:
              - { step: test, field: status, operator: equals, expected: failed }
            steps:
              - { kind: agent_task, id: patch, name: Patch }
        else:
          - { kind: shell_command, id: note, name: Note, command: echo }
  - { kind: shell_command, id: last, name: Last, command: \"true\" }
";

    /// A step a branch skipped (BRUK-173) shows as skipped where it is on the diagram, and counts
    /// as where its branch is when a loop's attempts are told apart: the attempt it was skipped in
    /// is the one it shows in.
    #[test]
    fn a_skipped_step_shows_in_the_attempt_its_branch_skipped_it_in() {
        let mut run = run_of(
            BRANCH_IN_LOOP,
            &[
                ("fix/test", Failed),
                ("fix/route/note", Skipped),
                ("fix/route/patch", Done),
                ("fix/test", Done),
                ("fix/route/patch", Skipped),
                ("fix/route/note", Done),
                ("last", Running),
            ],
        );
        for step in &mut run.steps {
            if step.status == Skipped {
                step.skipped_by = Some(path("fix/route"));
            }
        }
        let latest = run.path_over_diagram(6);
        assert_eq!(
            latest.attempts(&path("fix")),
            Some(&LoopAttempts {
                picks: vec![0, 3],
                shown: 1,
            })
        );
        assert_eq!(
            shows(
                &latest,
                &["fix/test", "fix/route/patch", "fix/route/note", "last"]
            ),
            [
                ("fix/test", Some(3)),
                ("fix/route/patch", Some(4)),
                ("fix/route/note", Some(5)),
                ("last", Some(6)),
            ]
        );
        let first = run.path_over_diagram(1);
        assert_eq!(
            shows(&first, &["fix/test", "fix/route/patch", "fix/route/note"]),
            [
                ("fix/test", Some(0)),
                ("fix/route/patch", Some(2)),
                ("fix/route/note", Some(1)),
            ]
        );
    }
}
