# Definitions

A module can add agents, composites, workflows and skills to every project's catalog through
`definitions`. Use the same files that a repository keeps under `.agents/bruk/`. Bruk applies
the same validation and requires no capabilities for contributing files. A module that supplies
only definitions can omit `init` and agent providers. See the [definitions guide](../projects/definitions.md).

Keep each file in the crate and register its ID without the file extension.

```rust
use factory_module_api::definitions::DefinitionBundle;

fn review_kit() -> DefinitionBundle {
    DefinitionBundle::new()
        .with_agent(
            "security-reviewer",
            include_str!("../definitions/agents/security-reviewer.md"),
        )
        .with_composite(
            "two-model-review",
            include_str!("../definitions/composites/two-model-review.yaml"),
        )
        .with_skill("threat-model", include_str!("../definitions/skills/threat-model.md"))
}

impl Module for ReviewKitModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.review-kit"), "Review Kit", "0.1.0")
            .with_description("Agents and composites for reviewing changes.")
            .with_definitions(review_kit().manifest())
    }

    fn definitions(&self) -> Option<DefinitionBundle> {
        Some(review_kit())
    }
}
```

| Kind | Written as | A repository keeps it in |
|---|---|---|
| `with_agent` | Markdown with YAML frontmatter | `.agents/bruk/agents/<id>.md` |
| `with_composite` | YAML statechart | `.agents/bruk/composites/<id>.yaml` |
| `with_workflow` | YAML statechart | `.agents/bruk/workflows/<id>.yaml` |
| `with_skill` | Markdown with YAML frontmatter | `.agents/bruk/skills/<id>.md` |

`DefinitionBundle::manifest` lists the IDs. `Module::definitions` must return exactly those
definitions, each once. An ID contains 1 to 64 lowercase letters, digits, `-` or `_`. A
workflow or composite must have a root `id` matching the bundle ID. One ID may name one
definition of each kind.

## Sending definitions from a local package

List the local IDs under `manifest.contributions.definitions` in `module.json`. For example,
`{"skills":["notes"]}` declares one skill. The Rust SDK sends the text from your bundle.
If you implement the [protocol](protocol.md) yourself, return the corresponding `definitions`
object in the result of `module.init`. Send the complete file text in `source`.

```json
{"definitions":{"skills":[{"id":"notes","source":"Keep a list of findings."}]}}
```

The four lists are `agents`, `composites`, `workflows` and `skills`. Omit empty lists.
Bruk rejects the registration if a list name is unknown or an ID is missing, repeated or
undeclared. Each project then checks the files when loading its catalog. Check the project's
definition diagnostics for invalid content or a chart ID that disagrees with the declaration.
Updating, disabling or removing the module refreshes the available definitions in each project.

## Calling a bundled chart

Contribute a complete [statechart](../workflows/statecharts.md) with states, transitions
and explicitly named invocations. Rewrite older step lists before shipping them. Bruk saves
the selected machine and its reachable composites at launch, so replacing a bundled file
affects new runs. Existing runs still need access to their registered operations.

- To run the module's agent, use `id: inspect`, `src: bruk.agent` and
  `input: {agent: acme.review-kit/security-reviewer, prompt: Review this diff.}`.
- To call the bundled composite directly, use `id: compare` and
  `src: composite/acme.review-kit/two-model-review`.
  Declare its inputs and outputs under `meta.bruk`. Pass values through `invoke.input` and
  publish results in the composite's root `output` map. Internal `steps` references are local
  to the child.
- For example, [Review and open PR](../../crates/factory-workflows/builtins/charts/review-and-open-pr.yaml)
  accepts `summary` and publishes `pr_url`. A caller using `id: publish` and
  `src: composite/review-and-open-pr` can supply `input: {summary: "Fix keyboard navigation"}`
  or omit it for the default `Automated workflow changes`. Read `steps.publish.pr_url` after
  completion.
- For a Rust handler, register a [step type](step-types.md) separately. The source
  `module/bruk.openrouter/model_call` names the operation on the enabled OpenRouter module.

An invocation's `description` is an author note. A module's literal argument named
`description` belongs under `invoke.input`. Annotate the argument map itself with
`$description`. Bruk keeps the notes out of provider requests.

## Resolving names

Bruk looks for an unqualified name in this order.

1. Project definitions
2. Definition packs listed in `bruk.yaml`
3. Enabled modules
4. Built-in definitions

Between modules the one loaded later wins. Refer to `acme.review-kit/security-reviewer` to
select that module's agent even when a project supplies its own `security-reviewer`.
An agent that extends its own unqualified ID builds on the next layer. For example, a project's
`reviewer` with `extends: reviewer` can build on a module's agent of the same name.

Avoid module IDs that collide with `builtin`, `project` or an existing definition pack.
Bruk reports namespace conflicts and invalid definitions on the Workflows page. A problem
in one definition need not prevent the others from loading.

The module's definitions are read-only. Saving a bundled workflow in the editor creates a
project copy, which then takes precedence. Turning the module off removes its definitions
from the catalog. See **Settings › Modules** for the list of contributions.
