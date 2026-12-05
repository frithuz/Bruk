# Module steps

A module can also add **workflow step types**, which the Workflow Editor offers under *From
modules* in its palette, each with the module's badge. The step inspector draws a step's form
from what its type describes, and the workflow keeps the step as a `module_step` naming the type
as `<module id>/<step type id>`:

```yaml
nodes:
  - kind: module_step
    id: notify
    name: Tell the channel
    uses: acme.chat/post
    with:
      channel: "#builds"
      message: "Plan ready: {{ steps.plan.output }}"
```

The runner renders the `{{ }}` expressions in `with:` and hands the values to the module as data,
never to a shell, so they may hold untrusted text. The step's summary becomes
`steps.<id>.output`, each output its type declares `steps.<id>.<output>`, and `exit_code` is 0, or
1 when the step failed; Validate warns about a `steps.<id>.<output>` its type doesn't declare. A
failed step fails the run, except in a loop, whose exit conditions judge it. A step whose type no
module that is on provides fails, saying which module it needs. A step type can also say what a
step used of a paid service, its tokens and its cost: the run counts them with its agent steps'. A
step that reports tokens without a cost adds its tokens and no cost, and the run's cost then says
it covers only the steps that reported one (see [Costs](../costs/README.md)).

Bruk gives a module step the step's environment, the project's variables and "Agent and steps"
secrets, as a shell step gets, and removes the run's secrets from its log, summary, outputs and
errors. A module can't be turned off while it runs a step. Modules are managed in Preferences ›
Modules (see [Managing modules](../modules/managing.md)); to write one, see
[Step types](../modules/step-types.md).

## Model call (OpenRouter)

Bruk's own **OpenRouter** module adds one: *Model call* sends one prompt, with an optional system
prompt, to a model through [OpenRouter](https://openrouter.ai), and its reply is the step's
output, as text or as JSON (any JSON object, or one that matches a JSON Schema; the JSON is also
`steps.<id>.json`):

```yaml
nodes:
  - kind: module_step
    id: summarize
    name: Summarize the plan
    uses: bruk.openrouter/model_call
    with:
      prompt: "Summarize in three bullet points: {{ steps.plan.output }}"
      model: openrouter/auto
```

Pick your OpenRouter key from Bruk's secrets under Preferences › Modules › OpenRouter, where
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
*OpenRouter needs an API key* goes once you pick a key under Preferences › Modules › OpenRouter,
*OpenRouter didn't accept an API key* once *Test Connection* or a call takes that key, and
*OpenRouter is out of credits* once a call with that key works; *The OpenRouter key was deleted*
stays until you dismiss it. Each item's button (**Create a Key**, **Manage Keys** or **Add
Credits**) opens the page on OpenRouter where you fix it, and **Dismiss** takes it away until a
step runs into the same problem again.
