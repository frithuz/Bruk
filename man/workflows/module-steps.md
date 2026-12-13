# Module steps

An enabled module can contribute operations to the workflow palette. Select one to inspect
the arguments, types and result fields it declares. The operation's registered name goes
directly in `invoke.src`. Bruk evaluates expressions in `input` as data and checks their types.
The module receives those values with the step environment and permitted secrets. Bruk
redacts known secrets from logs and results. Review the module's capabilities before enabling it.

An unknown source prevents launch. Check the module ID and operation ID, turn on the module in
Settings › Modules, reload the workflow and validate again. See
[Managing modules](../modules/managing.md) or [Writing a step type](../modules/step-types.md).

## Model call (OpenRouter)

The OpenRouter module sends a prompt to a model with your configured account. Running this
example can incur charges. The reply becomes `steps.summarize.output`. In JSON mode the operation
also supplies `steps.summarize.json`. A refusal or invalid reply can be
a completed result with exit code 1. Check the code before using the reply. An execution error
follows `onError` if supplied.

```yaml
id: summarize-plan
meta:
  bruk:
    inputs:
      plan: {type: string, required: true}
initial: summarize
states:
  summarize:
    invoke:
      id: summarize
      src: module/bruk.openrouter/model_call
      input:
        prompt: "Summarize in three bullet points: {{ inputs.plan }}"
        model: openrouter/auto
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: done
        - target: failed
  failed:
    invoke:
      id: invalid_reply
      src: bruk.fail
      input: {message: No usable model reply.}
  done: {type: final}
output: {summary: "{{ steps.summarize.output }}"}
```

Pick your OpenRouter key from Bruk's secrets under Settings › Modules › OpenRouter, where
*Test Connection* shows what the key has used and may still spend, and set the model steps use
unless they name one (`openrouter/auto`, which lets OpenRouter pick, unless changed). A step can
also pick its own key. Each call's tokens and cost, as OpenRouter reports them, show on the step
and count toward the run.

The step's outputs also include the model that answered, the finish reason, the token counts and
the cost; with your own provider key on the OpenRouter account, the provider's charge is included.
A key OpenRouter refuses, an account out of credits and a picked key that was deleted each fail the
step, saying why, and so does a step that runs with no key picked. Each also puts an item in the
Inbox's **Setup** list, with the OpenRouter module's badge, and shows a macOS notification whose
title starts with the module's name ("OpenRouter: OpenRouter needs an API key"):
*OpenRouter needs an API key* goes once you pick a key under Settings › Modules › OpenRouter,
*OpenRouter didn't accept an API key* once *Test Connection* or a call takes that key, and
*OpenRouter is out of credits* once a call with that key works; *The OpenRouter key was deleted*
stays until you dismiss it. Each item's button (**Create a Key**, **Manage Keys** or **Add
Credits**) opens the page on OpenRouter where you fix it, and **Dismiss** takes it away until a
step runs into the same problem again.
