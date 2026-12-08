# Step types

A module can contribute workflow step types (`step.type`): kinds of step a workflow runs through
the module, such as posting to a chat channel or making one model call. Each type shows in the
Workflow Editor's palette under *From modules*, with its title, subtitle, badge and the module's
name. A step added from there, or written in a workflow's YAML, is a `module_step` that names its
type as `<module id>/<step type id>` and sets the type's inputs under `with:`:

```yaml
steps:
  - kind: module_step
    id: notify
    name: Tell the channel
    uses: acme.chat/post
    with:
      channel: "#builds"
      message: "Plan ready: {{ steps.plan.output }}"
```

Implement `steps::WorkflowStepHandler`, list its id in the manifest, and return it from
`Module::step_handlers`:

```rust
use factory_module_api::steps::{
    StepExecOutcome, StepExecRequest, StepLogSink, StepPort, StepTypeDescriptor, StepValueType,
    WorkflowStepHandler,
};

struct PostUpdate;

impl WorkflowStepHandler for PostUpdate {
    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static("post"), "Post update", "PU")
            .with_subtitle("Posts a message to a chat channel")
            .with_input(StepPort::text("channel", "Channel").with_required(true))
            .with_input(StepPort::text("message", "Message").with_required(true))
            .with_input(StepPort::new("urgent", "Urgent", StepValueType::Bool))
            .with_output(StepPort::text("message_id", "Message id"))
    }

    fn execute(
        &self,
        ctx: &ModuleContext,
        request: StepExecRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        let channel = request.text_input("channel").unwrap_or_default();
        log.info(&format!("Posting to {channel}"));
        // The project's CHAT_TOKEN reaches the command through the step's environment.
        let spec = ProcessSpec::new("chat")
            .with_args(["post", "--channel", channel])
            .with_env_mode(ProcessEnvMode::Session(request.env_token.clone()))
            .with_stdin_bytes(request.text_input("message").unwrap_or_default().as_bytes().to_vec());
        let output = ctx.process().run(spec, cancel)?;
        if !output.success() {
            return Ok(StepExecOutcome::failed(format!("Couldn't post: {}", output.stderr.trim())));
        }
        Ok(StepExecOutcome::succeeded(format!("Posted to {channel}"))
            .with_output("message_id", output.stdout.trim()))
    }
}

impl Module for ChatModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.chat"), "Chat", "0.1.0")
            .with_capability(Capability::process())
            .with_step_type(StepTypeId::from_static("post"))
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![Arc::new(PostUpdate)]
    }
}
```

A step type's id only has to be unique within its module, since workflows name it with the module's
id. Bruk asks for each type's descriptor and form once, when the module is turned on, and refuses
the module when they don't hold up: the manifest and `step_handlers` disagree, a descriptor has no
title, a badge that isn't one or two letters, an input or output id that isn't one (up to 64
lowercase letters, digits, `_` and `-`, starting with a letter) or that it lists twice, or an output
Bruk records itself (see below), or the form has a field that isn't one of the type's inputs or
doesn't give values of its type. A module that is off contributes no step types; a workflow step
whose type isn't on fails when the run reaches it, saying which module it needs, and the step
inspector says so too.

| Method | Called for |
|---|---|
| `descriptor` | The palette card, the step inspector, and what a step's `with:` may set |
| `settings_schema` | The step inspector's form; by default a field per input (`StepTypeDescriptor::default_schema`) |
| `execute` | Each step of the type a run reaches, on the run's thread |

## Inputs and outputs

A step's inputs are the descriptor's `inputs`, each a `StepPort` with a `StepValueType` (text, a
whole number, a number, on or off, a list of text, or any JSON value). The step inspector edits
them with a form Bruk draws from `settings_schema`, with the same controls as a settings pane: give
a field a default, a placeholder, a choice of values, or make it a secret picker, whose value is a
reference the module reads with `ctx.secrets().get_picked(...)` (and the `secrets` capability).
Each field's id has to be one of the inputs, of a kind that gives values of the input's type.

Before `execute`, Bruk renders the `{{ }}` expressions in the step's `with:` (`inputs.*`,
`steps.*`, `loop.*`), reads text written for a number or a switch as one, fills in the form's
defaults, and checks every value against its field and its input
(`StepTypeDescriptor::prepare_inputs`). A step whose inputs don't fit fails without reaching the
module, and the editor's Validate finds the same problems beforehand, leaving values with a `{{ }}`
to the run. The module gets the values as data in `StepExecRequest::inputs` (`text_input`,
`bool_input`, `integer_input`), never through a shell, so they may hold text no workflow author
wrote, such as the issue's title.

What the step returns becomes its outputs for the steps after it:

| Output | Holds |
|---|---|
| `steps.<step id>.output` | the outcome's `summary`, which is also the step's preview |
| `steps.<step id>.<output>` | each output the descriptor declares, from the outcome's `outputs` |
| `steps.<step id>.exit_code` | `0` when the step succeeded, `1` when it failed |

Return `StepExecOutcome::failed(...)` when the step ran and its work failed (a check found problems,
a service said no): the run fails, unless the step is in a loop, whose exit conditions decide
whether to try again. Return `Err` when the step couldn't run at all: the run fails, in a loop too.
Outputs the descriptor doesn't declare are left out, with a warning in the step's log, and an output
can't be named `output`, `exit_code`, `stdout` or `stderr`, which Bruk records itself.

## Running a step

`StepExecRequest` carries the step's id and name, the run's id, its working directory (its
worktree or the project's checkout), the project, the run's issue when it has one, the loop attempt,
and `env_token`: the step's environment, the project's variables and "Agent and steps" secrets, as a
shell step gets them. Pass the token to `ProcessEnvMode::Session` so a process gets them without the
module holding them, or read them with `EnvironmentService` (`agent_env` needs
`Capability::AgentEnvironment`). The token is good only during the call.

Lines given to the `StepLogSink` show in the step's transcript, an error or a warning with its badge
(`ERR`, `WARN`), in one *Run* entry named after the step's `uses:`, which opens by itself when the
step fails; Bruk keeps the first 120 lines. Bruk removes the run's secrets, and any the module read,
from every line, from the summary and outputs, and from the error, before anyone sees them or a
later step reads them; it redacts each line on its own, so don't split a value across lines. The
module counts as busy while a step runs, so it can't be turned off mid-step, and Stop fires the
`CancelToken`: stop and return `ModuleError::Cancelled`.

## Steps that only read

A parallel block's lanes run at once in the run's files, and for now they can only read them (see
[Parallel blocks](../projects/definitions.md#parallel-blocks)). A step type writes unless its
descriptor says otherwise, so a step of it in a lane keeps its workflow from running, and Validate
says so. A type that leaves the run's files as they are says it with `with_writes(false)`:

```rust
StepTypeDescriptor::new(StepTypeId::from_static("post"), "Post update", "PU")
    .with_writes(false)
```

Bruk holds it to that: once a step of such a type has run, Bruk checks the run's files, puts back
what changed and fails the step ("`notify` changed `notes.md` though its type says it doesn't
write"). With other steps running beside it, Bruk checks once they've all ended, and the last of
them to end fails, naming them all. One that checked out another branch holds the run as Frozen.

## Usage and cost

A step that pays for what it does, such as a model call, says what it used with
`StepExecOutcome::with_usage`, giving the same `agent::UsageReport` an agent's turn reports:

```rust
let usage = UsageReport::default()
    .with_input_tokens(reply.prompt_tokens - reply.cached_tokens)
    .with_cache_read_tokens(reply.cached_tokens)
    .with_output_tokens(reply.completion_tokens)
    .with_cost_micros(reply.cost_micros) // what the service billed, when it says
    .with_model(reply.model.clone());
Ok(StepExecOutcome::succeeded(reply.text).with_usage(usage))
```

Bruk adds the tokens and the cost to the run's and shows them on the step; it sets no spending
limit. Count each token once (cached tokens apart from the input, reasoning apart from the output),
and leave `cost_micros` unset when the service doesn't say what the call cost: Bruk keeps no price
list, so the step counts its tokens and no cost, and the run's cost says it covers only the steps
that reported one. Set `cost_is_estimate` when the cost the service reports is its own figure at
list prices rather than what it billed. A failed outcome can carry usage too, since the tokens were
spent; an `Err` can't. A report's
`scope` and context window mean nothing for a step. The OpenRouter module reports each model call's
tokens and the cost OpenRouter billed this way.
