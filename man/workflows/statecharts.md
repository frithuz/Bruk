# Authoring a workflow

Save one YAML statechart under `.agents/bruk/workflows/` or create a workflow from Workflows.
Start with this machine. It prints the subject in the run's checkout. The shell reads the value
from its environment so punctuation in the subject cannot become a command.

```yaml
id: greeting
meta:
  bruk:
    name: Greeting
    inputs:
      subject: {type: string, default: World}
initial: greet
states:
  greet:
    invoke:
      id: say_hello
      src: bruk.shell
      input:
        command: 'printf "Hello, %s!\n" "$SUBJECT"'
        env: {SUBJECT: "{{ inputs.subject }}"}
        writes: false
      onDone: {target: done}
  done: {type: final}
```

Bruk accepts its supported XState MachineJSON fields directly in YAML. Earlier lists of steps
and saved positions cannot run. Rewrite those files as states with explicit transitions, validate
the draft and start a new run. Bruk doesn't convert files or resume an earlier format.

To record a typed observation when work completes or a particular route wins, see
[Attach an event to a completion or route](events.md#attach-an-event-to-a-completion-or-route).

## Editing a chart

Choose a state on the canvas. To group work, add a state, select it and use **Add initial** for
its first child and **Add child** for another. Set the target of the first child's completion
to the second. For independent paths choose a parallel parent and add a region for each path.
Inside each region, set its own initial state. The parallel example below uses the same child
name twice. The full path through the region distinguishes the cards.

Choose an operation from the palette and fill in its invocation ID and inputs. In its completion
transitions put the most specific condition first. Use **Add condition** and the ordering controls
to put a fallback without a guard last. The first matching transition wins. Swap the guards in a
draft to see how an outcome that matches both can change destination. Moving a card on the canvas
changes its layout. Change a target to change the route.

Switch to YAML to inspect the same definition. Follow a diagnostic to the object and source
location, correct the value and validate again. You can keep editing a broken draft. Fix errors
before running it. Save and reopen to check the result. A save without changes preserves the file
byte for byte. A field edit touches the affected range, keeping other comments, quoting, blank
lines and line endings. If the file changed on disk, compare your draft, reload the external
changes and reapply your edit. A run uses the definition saved at launch, including its composites.

- A **state key** such as `greet` names a state in its parent. A target such as `done` selects
  a sibling. Give a state an explicit `id: finish` to address it as `target: '#finish'`.
- Every **invocation ID** such as `say_hello` must be nonempty and unique in the whole machine,
  including nested states and parallel regions. Keep it when you rename or move the state.
  The result reference `steps.say_hello.stdout` will still work.
- A **runtime attempt** identifies one execution of that invocation. Each repeat has its own
  history entry. The result under `steps` is the latest for that ID. A composite has its own IDs
  and data, so its internal names can be reused in the parent.

## Exporting JSON

To [share the saved workflow](README.md#sharing-a-workflow), export it from the Workflows page.
For the current editor version, choose **Export JSON…** in the editor. Pick a format, then choose where
to save the file. The copy includes unsaved edits. Exporting leaves the YAML and the run
history alone. Bruk never uploads the file.

- **XState diagram** produces a local, data-only MachineJSON file. It replaces names with
  `s0` for the root and `s1`, `s2` and so on in YAML order, visiting children before the next
  sibling. It keeps groups, parallel lanes, initial states and destinations. The shape and
  order remain visible. Names, inputs, commands, prompts, notes and results stay private.
- **Full definition** keeps the authored fields, including descriptions, guards, actions,
  commands, prompts and input defaults. Check for secrets before sharing it. YAML comments
  and formatting have no JSON equivalent. References to composites stay references.
  A tool that runs this definition needs Bruk’s implementations.

To inspect the diagram with XState 6.0.0-beta.15, run `xstate inspect workflow.xstate.json`
with that version installed. Each route has a manual event such as `done_1`, `error_2` or
`after_3`. The number identifies the route in chart order. Send an event to explore a branch.
The diagram skips work, conditions and real waits. A single unconditional group completion
uses the internal `xstate.done.state` event. Let the machine generate it when the group finishes.
Do not send it yourself. Use the diagram to see possible routes, and
[simulate outcomes](../agents/bruk-help.md#trying-hypothetical-outcomes) to test Bruk’s decisions.

## Approval and waiting cycles

Here the state is `review` and its invocation is `frontend_review`. **Ask for changes** followed by
**Send request** completes the gate and sends the note to the agent. The loop waits for work
and another decision each time.
Approval publishes the latest answer as the machine's output.

```yaml
id: revision
initial: review
states:
  review:
    invoke:
      id: frontend_review
      src: bruk.gate
      input: {prompt: "Approve this change or describe the revision."}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: revise
        - target: done
  revise:
    invoke:
      id: revise_ui
      src: bruk.agent
      input:
        agent: implementer
        prompt: "Address this review note: {{ steps.frontend_review.output }}"
      onDone: {target: review}
  done: {type: final}
output: {answer: "{{ steps.frontend_review.output }}"}
```

An unconditional `always: {target: review}` on an otherwise empty `review` state would loop without
waiting. Replace that automatic transition with the gate above, or put a positive wait such as
`after: {5s: {target: review, reenter: true}}` in a polling state. Use `reenter: true` to start
a fresh invocation on a self-transition. Bruk rejects provable automatic cycles and limits how
many automatic transitions can follow one event.

## Conversational agent steps

Set `conversation: true` to let an agent use Bruk's `ask_questions` tool. The agent can ask
several questions together and follow up after you reply. When the turn ends, Bruk releases
the agent and keeps the step open. Time spent waiting for you doesn't count toward the step
timeout. You can quit Bruk and return to the questions in the Inbox. The agent must support
reopening a session and have access to Bruk's question tool. If repository settings block
that tool, the step fails before the agent receives the prompt. For a read-only conversation,
use an agent that enforces read-only access or give the step an isolated worktree that no
other lane shares. A temporary copy would disappear between turns.

Find the workflow run and step in the Inbox. Pick a suggestion or type an answer for each
question. You can edit a suggestion before choosing **Send Answers**. Bruk sends the answers
together in the original session, with the same working directory and access rules. Bruk
redacts recognized secrets before saving or sending your answers. If it can't check the
project's secrets or save the answers, the questions stay open. Fix the problem and choose
**Send Answers** again. **Answers sent** means Bruk has saved the answers for delivery.

The first successful turn with no questions publishes the result. **Stop Run** closes pending
questions. If Bruk can't reopen the original session with the same access, the run ends.
Changing the sandbox, removing a required MCP server or changing the environment variable
that selects a server can prevent a session from reopening. Start a new workflow run to try again.
If the agent is signed out, is out of quota, takes too long to answer or quits before it gets your
answers, the run is [held](held-runs.md) instead and keeps them, along with any other open
questions. Choose **Resume** to send them.

Use a separate `bruk.gate` to require approval. In this example the reviewer checks each plan
before you see it. Answering questions never approves a plan.

```yaml
id: plan_review
initial: plan
states:
  plan:
    invoke:
      id: planner
      src: bruk.agent
      input:
        conversation: true
        prompt: "Use ask_questions to clarify scope, then propose a plan."
      onDone: {target: critique}
  critique:
    invoke:
      id: reviewer
      src: bruk.agent
      input: {prompt: "Critique this plan. {{ steps.planner.output }}"}
      onDone: {target: review}
  review:
    invoke:
      id: review
      src: bruk.gate
      input:
        revise: planner
        prompt: |
          Proposed plan
          {{ steps.planner.output }}

          Reviewer feedback
          {{ steps.reviewer.output }}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: plan
        - target: done
  done: {type: final}
```

`revise` names the earlier **invocation** (`planner`). The planner must finish successfully
on every path to the review gate. Route the `request_changes` answer back to its
**state** (`plan`) in the same lane. Bruk sends your note to the planner's original session,
then runs the reviewer again. You can repeat this cycle until you choose **Approve**.
Without an explicit revision reference, visiting the same state again starts a fresh session.

## Expressions and data

Read launch arguments from `inputs`, completed results from `steps`, and your own fields from
`context`. Use `event` only for the event currently being handled. A guard's `expr` is an
expression directly. A whole value like `"{{ event.output.exit_code }}"` retains its type.
Surround it with text to produce a string. Objects and arrays in text become compact JSON.
Bruk never evaluates the resulting text again.

| Example | Meaning |
| --- | --- |
| `steps["build-ui"].stdout` and `context.files[0]` | Select a literal key or a zero-based array index. |
| `exists(context.note) && context.note != null` | Check presence and then exclude explicit null. |
| `trim(steps.frontend_review.output ?? '')` | Use the fallback for a missing or null value. |
| `context.attempt + 1 <= 3 && !context.blocked` | Combine arithmetic, comparison and boolean logic. |
| `contains(lower(inputs.subject), 'test')` | Search text. Other text functions include `upper`, `starts_with` and `ends_with`. Use `len` on text or arrays. |

Use decimal numbers, quoted strings, `true`, `false` and `null`. Use parentheses to group
expressions. Arithmetic supports `+ - * / %`. Adding two strings concatenates them.
Comparisons support `== != < <= > >=`. There is no implicit conversion. For example,
`context.attempt + '1'` needs a number in place of the string, and a guard returning text needs
an explicit comparison. A missing property is an error outside `exists` or the left of `??`.
Check spelling first. If a path can genuinely skip a call, supply a default.
`&&`, `||` and `??` skip evaluation of an unnecessary right side.

Each expression allows 4,096 UTF-8 bytes, 256 operations and 32 levels of nesting. A template
allows 4,096 operations across its fields. Parsing and evaluation each have a 1 MiB data budget.
Keep complex rules, large transformations and external calls in a registered operation.
Expressions cannot run scripts, call the host or loop.

## Local file artifacts

Choose a shell invocation on the canvas. In **Details → Local files**, enter a logical name such
as `report` and choose **Add output file**. Set the file name and media type. On a later shell
invocation, choose **Add input file**, then **Choose an output file** to bind a producer.
The picker fills in its media type. The input can use a different file name. Switch to YAML to
see the same declarations. Saving and exporting a definition keeps those declarations. The files,
version IDs and temporary directories belong to a run.

This example preserves a Markdown plan and a JSON test report when the test exits with code 7.
The second command checks both files. The optional binary log was never written, so the command
sees no log file.

```yaml
id: local-files
initial: test
states:
  test:
    invoke:
      id: check
      src: bruk.shell
      input:
        command: |
          printf '# Plan\n' > "$BRUK_OUTPUT_DIR/plan.md"
          printf '{"passed":false}' > "$BRUK_OUTPUT_DIR/report.json"
          exit 7
        artifacts:
          outputs:
            plan: {path: plan.md, media_type: text/markdown}
            report:
              path: report.json
              media_type: application/json
              max_bytes: 4096
              schema:
                version: 1
                properties: {passed: {type: boolean}}
                required: [passed]
            log: {path: log.bin, media_type: application/octet-stream, required: false}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 7}}
          target: inspect
        - target: failed
      onError: {target: failed}
  inspect:
    invoke:
      id: read_files
      src: bruk.shell
      input:
        artifacts:
          inputs:
            plan: {from: steps.check.artifacts.plan, path: plan.md, media_type: text/markdown}
            result: {from: steps.check.artifacts.report, path: result.json, media_type: application/json}
            log: {from: steps.check.artifacts.log, path: log.bin, media_type: application/octet-stream, required: false}
        command: |
          test -s "$BRUK_INPUT_DIR/plan.md" &&
          test -s "$BRUK_INPUT_DIR/result.json" &&
          test ! -e "$BRUK_INPUT_DIR/log.bin"
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: done
        - target: failed
      onError: {target: failed}
  failed:
    invoke: {id: failed, src: bruk.fail, input: {message: "Check the local files."}}
  done: {type: final}
```

To try a binary log, add `printf '\000\377' > "$BRUK_OUTPUT_DIR/log.bin"` before `exit 7`
and change the last test from `test ! -e` to `test -s`.

Write each output to one file directly under `$BRUK_OUTPUT_DIR`. Read input copies under
`$BRUK_INPUT_DIR`. Use up to 16 files in each direction. Give each a distinct name and file
name within its group. Names use lowercase letters, digits, underscores and hyphens. Use a
single file name for `path`. Directories and links are rejected. Each file has an 8 MiB limit.
Set `max_bytes` to a smaller positive integer to tighten it.

An input's `from` is a direct reference in the same machine. Use
`steps["run-tests"].artifacts.report` for a hyphenated invocation ID. The usual parallel
visibility rules apply. In expressions, `steps.check.artifacts.report` is an opaque version ID.
Use `exists(steps.check.artifacts.log)` to check presence. The declaration gives neither
expressions nor telemetry access to the file's fields. Files stay local. Shell commands still
run with normal shell access and anything printed goes to the transcript.

Files are required by default. Set `required: false` separately on the output and input to
allow absence. A missing required input, including one skipped on a branch, takes `onError`
before the command starts. Bruk checks outputs before `onDone` even for a nonzero exit.
An unreadable, oversized or invalid file takes `onError`, including an optional file that
exists but fails verification. Handle retry or recovery in the chart.

Use `text/markdown` for a UTF-8 plan and `application/octet-stream` for arbitrary bytes.
Bruk checks JSON syntax for `application/json` and media types ending in `+json`. An optional
`schema` checks a JSON object. Give it a positive integer `version` and named `properties` of
type `string`, `integer`, `number`, `boolean`, `"null"`, `array` or `object`. List any mandatory
properties in `required`. Extra properties are allowed. The producer and consumer must agree
on media type and, when both declare a schema, on that schema and version.

To check the example offline in [Bruk Help](../agents/bruk-help.md), get
`manual/workflows/statecharts/local-files` with `get_example` and pass its YAML to
`validate_workflow`. Try replacing `steps.check.artifacts.report` with
`steps.check.artifacts.plan` on the JSON input. Validation reports the incompatible media
type at `from`. Change it back to validate successfully. Validation reads no run files.

### Agent replies and files

A read-only planner can supply a file without writing to the checkout. On the agent invocation,
add an output file and choose **Save reply instead**. Set its media type to `text/markdown`.
In YAML, put `artifacts: {outputs: {plan: {from: reply, media_type: text/markdown}}}`
under `invoke.input`. Give the invocation the ID `draft`. The next agent can bind the plan with
`artifacts: {inputs: {plan: {from: steps.draft.artifacts.plan, path: plan.md, media_type: text/markdown}}}`.

Bruk saves the redacted reply once under the chosen name and leaves the ordinary `output`
empty. An empty reply counts as absent. A failed turn publishes no reply. For agent sessions
exchanging artifacts, Bruk excludes text from telemetry from the start, including partial
replies and retries, even when a recipient has permission to capture replies or saving fails.
Approved usage, timing and outcome data can still be sent.

For a writing agent, use a `path` instead of `from: reply` to collect a file. Ask the agent to
read `$BRUK_INPUT_DIR/plan.md` and write its result under `$BRUK_OUTPUT_DIR`. The provider's
sandbox and tool restrictions still apply. Providers that support extra folders also get
the paths in their system instructions. A [module step](../modules/step-types.md#running-a-step)
with environment access can use these same directories. Each consumer gets its own temporary
copies outside the checkout. Editing a copy leaves the saved file unchanged.

### Files at a review gate

On a `bruk.gate` invocation, choose **Local files** and add an input for each file
the reviewer needs. The gate reads the saved version directly, so omit `path`.
For example, to review the planner's output, put
`artifacts: {inputs: {plan: {from: steps.draft.artifacts.plan, media_type: text/markdown}}}`
under `invoke.input`. Use `version` to specify an earlier version as described below.
A gate accepts inputs only.

Bruk checks the files before opening the gate and again when resuming the invocation.
An invalid required input takes `onError`. Once the gate opens, Bruk verifies the required
versions again before accepting **Approve** or a custom choice. A failed check leaves
the review open. A standard `request_changes` answer is still available.
Each try has its own answer and file references. A later revision leaves the earlier review intact.

With a file declaration, `steps.review.review_id` identifies the decision made by the
invocation named `review`. This opaque reference contains no review note or file data.
Using it grants no access to the local files.

### Earlier versions and composites

To keep a specific version, use a `bruk.assign` action with
`params: {field: approved, value: "{{ steps.draft.artifacts.plan }}"}`. Then add
`version: context.approved` beside the input's `from: steps.draft.artifacts.plan`.
Even after `draft` runs again, this selects the saved version. The ID must belong to that
output of that invocation in the current scope and run. A missing or corrupt required
version takes `onError` before the consumer starts.

For a composite, declare its file ports in YAML. For example, under `meta.bruk.artifacts`,
set `inputs: {plan: {media_type: text/markdown}}` and
`outputs: {review: {from: steps.check.artifacts.notes, media_type: text/plain}}`.
On the caller's `invoke.input`, set
`artifacts: {inputs: {plan: {from: steps.draft.artifacts.plan, media_type: text/markdown}}}`.
The child step `check` can now use `from: inputs.artifacts.plan` with a local file name
and media type. Give it a text output named `notes`. If the composite invocation ID is
`inspect`, the caller sees `steps.inspect.artifacts.review`. Only declared ports cross
each boundary. The version ID stays the same through nested calls.

### Repeated visits and parallel results

Each try in [Activity](following-a-run.md#activity) keeps its own files.
To group related attempts, put
`group: "{{ context.slice }}"` beside `inputs` and `outputs` in the invocation's
`artifacts` mapping. Use a short local label such as a slice number or ID. Bruk records
it when the invocation starts. Returning to a slice or choosing **Retry Step** creates
another attempt even when the label, command, and report bytes are identical.

When a check runs again, an omitted optional file stays absent. A missing required file
takes `onError`. Neither outcome brings back the previous report. The earlier report stays
in local history, including one saved before a nonzero exit. Use an explicit saved version
to refer to it. Pausing and reopening a run preserves pending inputs. Bruk checks those
versions again before giving a step its files. A file captured just before an interruption
doesn't establish that the operation succeeded.

Two parallel lanes can both produce `report` under different invocation IDs. A lane can use
its own files before the join. Outside the block, only lanes kept by `bruk.join` publish
their files. With `policy: pick`, the files become available after `bruk.pick` selects a lane.
A failed join publishes no files. Saving a version ID in context cannot bypass the selection.

## Failure and bounded retries

This command deliberately exits with code 1. Try changing it to 0. Both are completed processes
and reach `onDone`. A command that Bruk cannot launch goes to `onError`. A shell that starts
and reports a missing executable with exit 127 still completed. The chart chooses to fail
immediately on 127. It tries other nonzero exits up to three times.

```yaml
id: retry-check
meta:
  bruk:
    delays:
      cooldown: {type: bruk.backoff, params: {field: attempt, base_ms: 500, max_ms: 4000, jitter: 0.1}}
context: {attempt: 0, last_code: null}
initial: begin
states:
  begin:
    entry: [{type: bruk.reset, params: {field: attempt}}]
    always: {target: test}
  test:
    entry: [{type: bruk.increment, params: {field: attempt}}]
    invoke:
      id: run_check
      src: bruk.shell
      input: {command: "exit 1", writes: false}
      timeout: 2m
      onTimeout: {target: retry}
      onError: {target: unavailable}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.exit_code == 0"}}
          target: passed
        - guard: {type: bruk.when, params: {expr: "event.output.exit_code == 127"}}
          target: failed
        - actions: [{type: bruk.assign, params: {field: last_code, value: "{{ event.output.exit_code }}"}}]
          target: retry
  retry:
    always:
      - guard: {type: bruk.attempts_left, params: {field: attempt, limit: 3}}
        target: wait
      - target: failed
  wait:
    after:
      cooldown: {target: test}
  unavailable:
    invoke: {id: launch_error, src: bruk.fail, input: {message: "Could not start the command."}}
  failed:
    invoke:
      id: exhausted
      src: bruk.fail
      input: {message: "Check failed after {{ context.attempt }} attempt(s)."}
  passed: {type: final}
```

For a fixed wait, replace `cooldown` under `after` with `5s`. Backoff doubles the base wait up to
the cap. Omit `jitter` for a predictable schedule. The timeout belongs to this invocation.
`bruk.reset` as a counter action resets a field. The separate operation `src: bruk.reset`
discards working changes, so use it only when you intend to discard them.

An unreachable tracker also follows the invocation's `onError`. Read `event.error.message` there.
An unhandled execution error fails the run. Reaching a successful final state can finish the run
even after a negative answer or nonzero exit. Use `bruk.fail` to fail intentionally.
[Retry Step](README.md#retry-step-on-a-failed-run) is a manual decision after failure.
[Recovery](held-runs.md#checking-interrupted-work) deals with uncertainty after interruption.
Pause suspends progress, a hold needs attention and Stop ends the run. None answers a gate.

## Parallel reviews

Both reviewers see the starting subject. Each lane owns a different field. Here the gates collect
feedback and both answers count as completed reviews. The report combines their notes after both
finish. A real approval policy can branch on each answer as in the revision example.

```yaml
id: reviews
context: {subject: Checkout, frontend: "", backend: ""}
initial: reviews
states:
  reviews:
    type: parallel
    states:
      ui:
        initial: review
        states:
          review:
            invoke:
              id: frontend_review
              src: bruk.gate
              input: {prompt: "Review the interface for {{ context.subject }}."}
              onDone:
                actions: [{type: bruk.assign, params: {field: frontend, value: "{{ event.output.output }}"}}]
                target: done
          done:
            type: final
            entry: [{type: bruk.lane, params: {status: ok, value: "{{ event.output }}"}}]
      api:
        initial: review
        states:
          review:
            invoke:
              id: backend_review
              src: bruk.gate
              input: {prompt: "Review the API for {{ context.subject }}."}
              onDone:
                actions: [{type: bruk.assign, params: {field: backend, value: "{{ event.output.output }}"}}]
                target: done
          done:
            type: final
            entry: [{type: bruk.lane, params: {status: ok, value: "{{ event.output }}"}}]
    onDone:
      actions: [{type: bruk.join, params: {field: results}}]
      target: report
  report:
    invoke:
      id: summary
      src: bruk.gate
      input: {prompt: "UI: {{ context.frontend }} / API: {{ context.backend }}"}
      onDone: {target: done}
  done: {type: final}
```

A lane sees its own updates. Its sibling's results and updates become available after the join.
If both assign `frontend`, validation reports that the parallel regions both write
`context.frontend`. Use separate fields even if you expect one to finish earlier. Writing a
whole object and a field inside it also overlaps. Joining the data doesn't select Git changes.
Pass the kept lanes as typed data to `bruk.merge` using `lanes: "{{ context.results.kept }}"`.
See [Parallel blocks](README.md#parallel-blocks) for workspace choices.

## Words for a run

On the canvas, select a state and open **Details › How people see this**.
Enter **Doing**, **Done** and **Next**. The example shows the running
phrase or its fallback while you type. Enter a **Part** or choose **Use
an existing part**. Under **Transitions**, use **When this happens** for
a route note. Clear a field to remove it, then choose **Save**. These
words appear in [the run views](following-a-run.md).

Give a state up to three short phrases under `meta.bruk.story`. Write what someone is
doing now, what they did and what they will do next. Leave out the person's name.
For example, Bruk can put “Claude is” before “writing tests that fail”.

```yaml
red:
  description: Check that a test catches the reported bug before changing the code.
  meta:
    bruk:
      name: Write failing tests
      story:
        doing: writing tests that fail
        done: wrote tests that fail
        next: write tests that fail
```

Each phrase is optional. Supply between 1 and 120 characters of text for each one
you use. Bruk can use the step name wherever a phrase is missing. The words and
the state's description stay with the run that started with them. They do not
change what runs or get sent as instructions to an agent.

### Group steps into parts

Put a short name in `meta.bruk.part` to group related steps together.

```yaml
red:
  meta: {bruk: {name: Write failing tests, part: "Build it, tests first"}}
```

Use the same name on each step in the part. Bruk lists parts in the order you
first mention them, even if a later step returns to an earlier part. Nested
states inherit the closest parent's part unless you give them one of their own.
A composite belongs to the part of the step that calls it each time. Use up to
60 characters per name. If only some steps have parts, Bruk warns about the
others and keeps them visible. Leave all parts out to keep a workflow together.

## Notes and payloads

A YAML comment can sit beside any line. A multiline `description` on an invocation travels with
that object. Neither participates in expressions, work or the execution digest. In an open map
such as `input`, `description` is literal data. Use `$description` for a note on the map and
`$$description` to send the literal key `$description`. These invocation fields illustrate a
module that declares a text argument named `description`.

```yaml
invoke:
  id: describe_change
  src: module/acme.reports/describe
  description: |
    This note explains why the report is needed.
    Even {{ expressions }} here remain plain text.
  input:
    $description: These are the report arguments.
    description: "Release report for {{ inputs.subject }}"  # sent to the module
```

On a transition, use `description` to explain the condition in the
[Route map](following-a-run.md#route-map). For example, write
`description: The tests pass` beside the guard. Editing **When this happens**
edits this same note. Only the guard controls the route.
See [composite inputs and outputs](../projects/definitions.md#composites) and
[a real module operation](module-steps.md) for complete examples.
