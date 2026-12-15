# Step types

Use a workflow step type (`step.type`) when a state needs to do work through your module.
An enabled module registers one source per type, named `module/<module id>/<step type id>`.
The registry gives the editor and runner the same typed inputs, outputs, workspace access
and module capabilities. This workflow calls OpenRouter with a text prompt and an integer
token budget. Enable OpenRouter and configure an API key before running it.

```yaml
id: review-summary
meta:
  bruk:
    inputs:
      budget: {type: integer, default: 250}
initial: review
states:
  review:
    invoke:
      id: frontend_review
      src: module/bruk.openrouter/model_call
      input:
        prompt: "Give two keyboard checks for a web form."
        max_tokens: "{{ inputs.budget }}"
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: done
        - target: declined
      onError: {target: unavailable}
  declined:
    invoke:
      id: report_decline
      src: bruk.fail
      input: {message: "The model declined. {{ steps.frontend_review.output }}"}
  unavailable:
    invoke:
      id: report_error
      src: bruk.fail
      input: {message: Could not run the model call.}
  done: {type: final}
```

`review` is a state key. The result belongs to `frontend_review`, the invocation ID.
Keep that ID when renaming or moving the state so `steps.frontend_review.output` keeps
working. It must be unique across the machine, including nested states and parallel regions.
A composite has its own scope. An execution of the same invocation on a later visit gets a
fresh runtime identity. See [Authoring a workflow](../workflows/statecharts.md).

If validation reports `Unknown or unavailable invocation source`, check the full source,
the module's manifest and **Settings › Modules**. An unavailable module contributes no
operations. Restore the original module before recovering an interrupted run that needs it.

## Register a handler

Here is a second operation, `module/acme.chat/post`. Implement `WorkflowStepHandler`,
declare `post` on the manifest and return the handler from `Module::step_handlers`.

```rust
use std::sync::Arc;
use factory_module_api::{
    CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    StepTypeId,
    services::{ProcessEnvMode, ProcessSpec},
    steps::{
        StepExecOutcome, StepExecRequest, StepLogSink, StepPort, StepTypeDescriptor,
        WorkflowStepHandler,
    },
};

struct ChatModule;
struct PostUpdate;

impl WorkflowStepHandler for PostUpdate {
    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static("post"), "Post update", "PU")
            .with_subtitle("Posts a message to a chat channel")
            .with_input(StepPort::text("channel", "Channel").with_required(true))
            .with_input(StepPort::text("message", "Message").with_required(true))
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

Bruk checks the manifest, descriptor and form when it enables the module. Declare each
handler exactly once. Give it a title, a one- or two-letter badge and unique port IDs per
direction. Each port ID starts with a lowercase letter and may contain lowercase letters,
digits, `_` and `-`, up to 64 characters. The form may edit declared inputs of matching types.

| Method | When Bruk uses it |
|---|---|
| `descriptor` | Register the source and its ports, display name, badge and workspace access |
| `settings_schema` | Build the input form. The default is `StepTypeDescriptor::default_schema` |
| `execute` | Dispatch a bound invocation on a worker thread |
| `operation_verifier` | Optionally read an exact receipt during [manual recovery](verification.md) |

## Inputs and outputs

Each `StepPort` declares a `StepValueType` of text, integer, number, boolean, string list or
JSON. A whole expression such as `"{{ inputs.budget }}"` preserves the integer. Text around it,
such as `"Limit {{ inputs.budget }}"`, produces a string and fails the `max_tokens` type check.
Validate checks known values and references. Bruk checks the rendered input against the
descriptor and the settings form before calling the handler. Use `StepTypeDescriptor::prepare_inputs`
to test form defaults and constraints.

Read the resulting data from `StepExecRequest::inputs` or its `text_input`, `bool_input`
and `integer_input` helpers. A secret picker yields a reference. Use `ctx.secrets().get_picked(...)`
with the `secrets` capability. Bruk checks for a [picker selection](settings-panes.md#picking-one-of-bruks-secrets)
for this module in the project or globally. A reference supplied by YAML or an expression
cannot grant access. Treat issue text, model replies and other external values as data.
Pass them as separate arguments or via standard input to a process.

The chart evaluates `invoke.onDone` guards in order. During those transitions the result is
`event.output`. In subsequent states use `steps.<invocation id>`. For the chat handler, an
invocation with `id: notify` publishes these fields.

| Field | Value |
|---|---|
| `steps.notify.output` | The outcome's summary, also used for the preview |
| `steps.notify.message_id` | The declared text output, when returned by the handler |
| `steps.notify.exit_code` | `0` for `StepExecOutcome::succeeded` or `1` for `StepExecOutcome::failed` |
| `steps.notify.status` | `completed` in either case |

A service that answers "channel archived" can return `Ok(StepExecOutcome::failed(...))`.
The chart can branch on exit code 1, try a different channel or route to `bruk.fail`.
Return `Err(ModuleError)` when the operation could not execute, for example if the service
could not be reached. Bruk then evaluates `invoke.onError`. Stop cancels the worker separately.

`with_output` accepts text. For a non-text port, supply the JSON encoding of its value.
Returning `"12"` for an integer port yields the number 12. Include required outputs even on a
negative result. Bruk drops undeclared outputs from built-in handlers with a warning.
An undeclared output from a local executable makes its reply invalid. The host reserves `output`,
`exit_code`, `status`, `stdout` and `stderr`.

## Running a step

`StepExecRequest` includes the invocation ID as `step_id`, display name, run ID, working directory,
project information and any issue number. Use [`operation_id`](verification.md) to correlate a
request with a provider receipt. The optional `attempt` counts visits to this invocation path
starting at 1. Use the operation ID for deduplication, since a rewind can reuse a number.

The call-scoped `env_token` grants access to the project's variables and "Agent and steps"
secrets. Pass it to `ProcessEnvMode::Session` to supply the environment to a process. To read
it through `EnvironmentService::agent_env`, request `Capability::AgentEnvironment`.

With that capability, a workflow can bind [local files](../workflows/statecharts.md#local-file-artifacts)
to your operation. Agree on file names with the workflow author. Read input copies under
`BRUK_INPUT_DIR` and write the declared output files directly under `BRUK_OUTPUT_DIR`
before returning. For example, use `ctx.environment().agent_env(&request.env_token)?`
and look up `BRUK_INPUT_DIR` in the result. These directories last for one invocation.
Keep their paths and contents out of logs and ordinary outputs. Bruk handles the file
declarations separately from `request.inputs`. A telemetry subscription grants no access.
Existing operations that define an `artifacts` port or an `artifact_versions` input retain
their original ports and cannot use this extension.

`StepLogSink` lines appear in the run transcript. Bruk retains the first 120 lines and redacts
known secrets in each line, summary, output and error. Avoid splitting a value across lines.
The module stays busy during execution. On cancellation, stop work and return `ModuleError::Cancelled`.

## Local step packages

List step IDs in `manifest.contributions.step_types`. Bruk registers each under
`module/<module id>/<step type id>`. The SDK returns your descriptors during initialization,
then serves `step.settings_schema` for each step. Bruk checks forms before publishing the module.

If you implement the [protocol](protocol.md) directly, read `params.id`, `params.request`
and `params.log` on `step.execute`. Return each log line via `callback.step_log` using that
log handle and a `value` with `message` and optional `level` (`info`, `warning` or `error`).
Wait for a null acknowledgement. Keep the environment token, callbacks, workspace and
cancellation separate for each call. Two lanes can use the same handler concurrently.

Return an explicit `status` of `succeeded` or `failed`, plus the summary, declared outputs
and any usage. An invalid or missing reply leaves the operation interrupted. Bruk keeps
the original dispatch for **Recover Run** without following the chart's error transition.

## Workspace access

A step type can write to the workspace by default. In a parallel state, a writing lane works in
its own Git copy. The chart selects and merges edits explicitly. For a handler that leaves files
untouched, such as the chat post above, declare the narrower access.

```rust
StepTypeDescriptor::new(StepTypeId::from_static("post"), "Post update", "PU")
    .with_writes(false)
```

Read-only lanes can share a checkout. Bruk checks for changes when a read-only operation ends,
or after the last concurrent reader leaves a shared checkout. A violation can fail the step and
a branch change can freeze the run. A read-only workspace still permits external effects such as
posting a message. Consider whether a provider can [verify those effects](verification.md).

## Usage and cost

For billable requests use `StepExecOutcome::with_usage` with the same `agent::UsageReport` an
agent turn would return.

```rust
let usage = UsageReport::default()
    .with_input_tokens(reply.prompt_tokens - reply.cached_tokens)
    .with_cache_read_tokens(reply.cached_tokens)
    .with_output_tokens(reply.completion_tokens)
    .with_cost_micros(reply.cost_micros) // what the service billed, when it says
    .with_model(reply.model.clone());
Ok(StepExecOutcome::succeeded(reply.text).with_usage(usage))
```

Count each token once. Exclude cached tokens from input tokens and reasoning tokens from
output tokens. Leave `cost_micros` unset when the service omits the price. Bruk counts the
tokens and marks the run cost as incomplete. Set `cost_is_estimate` for a provider estimate.
A failed outcome can carry usage. An execution error cannot. Bruk ignores `scope` and context
window for module steps. See [OpenRouter's implementation](../../crates/factory-module-openrouter/src/step.rs).
