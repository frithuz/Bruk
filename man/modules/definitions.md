# Definitions

A module can add definitions (`definitions`) to every project's catalog: agents, composites,
workflows and skills, written exactly as a repository writes them under `.agents/bruk/` (see
[Definitions](../projects/definitions.md) for the keys each file takes). They're
data, with no code in them: Bruk reads each one as it reads the same file in a repository, with
the same checks (unknown keys, step ids, shell steps that take untrusted text), and a module needs
no capability to add them. A module that only adds definitions needs no agent, and no `init`.

Keep the files in the crate and list each with its id, the file name a repository would give it
without its extension:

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
| `with_composite` | YAML | `.agents/bruk/composites/<id>.yaml` |
| `with_workflow` | YAML | `.agents/bruk/workflows/<id>.yaml` |
| `with_skill` | Markdown with YAML frontmatter | `.agents/bruk/skills/<id>.md` |

The manifest lists the ids (`with_definitions`, which `DefinitionBundle::manifest` builds for you),
and `Module::definitions` returns exactly those, each once; Bruk refuses a module whose two lists
differ. Ids are 1 to 64 lowercase letters, digits, `-` and `_`, as in a repository, and an `id:`
inside a file has to say the same as the id it's listed with. One id may name one definition of each
kind.

While the module is on, its definitions are in every project's catalog under its id
(`acme.review-kit/security-reviewer`), below the repository's own:

`Project > definition packs (bruk.yaml) > installed modules > built-in`

So **the repository always wins**. An unqualified name (`security-reviewer`) that the project or
one of its definition packs also defines means theirs, and the module's is reached by its
qualified name; a name only the module defines means the module's, and one it shares with Bruk's
built-ins (`reviewer`) means the module's over Bruk's. Between modules, the one loaded later wins.
A definition's unqualified `extends` of its own id reaches the layer below it, so a project's
`reviewer` with `extends: reviewer` builds on the module's, which can build on Bruk's. References
inside a module's definitions follow the same rules, so qualify the ones that must reach the
module's own (`agent: acme.review-kit/security-reviewer`). A module whose id is the name of a
project's definition pack, or `builtin` or `project`, adds nothing to that project's catalog, and
the project's Workflows page says why.

Bruk shows a module's definitions with its badge ("Module · Review Kit"): workflows on the Workflows
page, agents and composites in the workflow editor's palette (under Agents and Composites), and
agents wherever one is picked. They're read-only: saving one of its workflows from the editor writes
a copy into the project, which then wins. A definition that doesn't load is listed with the reason
on each project's Workflows page, named `<module id>/<folder>/<id>.<extension>` (see
[Definitions](../projects/definitions.md) in the user guide), and the module's other definitions
load anyway. Turning the module off takes its definitions out of every catalog, and turning it on
puts them back. Preferences › Modules lists them under what the module contributes.
