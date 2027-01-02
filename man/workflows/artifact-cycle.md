# Author a workflow with local artifacts

Use the [local artifact cycle](../../examples/artifacts/README.md) to follow a plan through
two reviews, two slices of work and a test retry. The [workflow](../../examples/artifacts/artifact-cycle.yaml)
and [scripted answers](../../examples/artifacts/turns.json) run together in an offline
Bruk Dev exercise. Its temporary project has an isolated worktree and fake agents.
Copying the workflow alone into your project would use your own agents.

The example takes the review loop from [Local feature development](local-feature.md) and applies it to normalizing a
name. Its answers and test cases are fixed. A complete development workflow would need
actual implementation, independent verification and a decision about shipping changes.

## Bind a plan to a decision

1. In **Draft**, save the planner's reply as a required JSON file named **plan**.
   Give the file a schema requiring a title and a list of criteria. This lets a read-only
   agent supply a plan without writing to the worktree.
2. Give the two parallel reviewers separate copies of the first plan. Each returns
   **findings**. The invocation identifies which reviewer produced each file.
3. At the [review gate](reviewing-artifacts.md), present the saved plan directly.
   Requesting changes returns to **Draft**. The second try in [Activity](following-a-run.md#activity)
   creates a new plan and a new review. In this example the chart expects exactly one revision.
4. On approval, save the plan's version ID. For every implementation step, select
   [that version](statecharts.md#earlier-versions-and-composites) as the input. The
   identifier lets the workflow choose a file without putting its contents in a prompt.

## Distinguish rework from retries

The first slice trims spaces. The second lowercases a word. Its first check passes,
but the separator rule still needs a multiword test. The workflow returns to **RED**
with the same slice number. The groups on the three baseline tests read **1, 2, 2**.
**GREEN** supplies a new answer each time.

The final check reads the first and last answers. It saves a valid failure report and
exits with code 7. The chart checks the exit code on `onDone` and retries once. The
next report passes. Both versions remain available. The optional extra log is absent.

If a required output is missing, malformed or over its size limit, the chart takes
`onError` where declared. For example, an empty plan reply or one missing its criteria
ends this run before review. An optional file may be absent, but a supplied file must
still pass validation. See [Local file artifacts](statecharts.md#local-file-artifacts).

## Choose permissions

Declare only the files each step needs. Agent tools, sandbox permissions and provider
support for extra folders still apply. Shell commands have their normal access. Avoid
printing file contents into logs or passing private text through ordinary outputs.
Bruk keeps declared replies out of telemetry. Saving a local file grants no permission
to send it to an external destination. Review [retention](README.md#keeping-local-artifacts)
before relying on run history for long-term storage.
