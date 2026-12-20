# Modules

Bruk includes Keychain, Claude, Codex, Antigravity, GitHub, It's a Plan, OpenRouter and the optional Langfuse exporter as built-in
modules. You can install more from a local folder or ZIP in **Settings › Modules**.

[Managing modules](managing.md) explains how to install a module, review its access, turn
it on or off, restart it, update it or remove it. A local module runs with your operating
system privileges. Only install programs you trust.

## Writing a module

Start with [Build a standalone module](standalone.md). Add a command and a settings pane,
package the executable with its resources, then try it in an isolated profile.

- **Rust** — [The crate](crate.md) shows how to use the
  [Rust SDK](../../crates/factory-module-sdk/src/lib.rs) to run the same
  [module traits](../../crates/factory-module-api/src/module.rs) as Bruk's built-in modules
  in your own process.
- **Any language** — Implement [native module protocol 1.0](protocol.md) over stdin and
  stdout. See the JSON schemas for the [package](../../protocol/1.0/package.schema.json),
  [manifest](../../protocol/1.0/manifest.schema.json) and [messages](../../protocol/1.0/rpc.schema.json).

## Contribution guides

Built-in and standalone modules support the same contribution points in module API 0.11.
Pick the ones your module needs.

| To add | Read |
| --- | --- |
| An agent Bruk can install and run | [Agent providers](agent-providers/README.md), [status and installing](agent-providers/installing.md), [signing in](agent-providers/signing-in.md), [agent settings](agent-providers/settings.md) and [sessions](agent-providers/sessions.md) |
| A store for managing secrets or linking existing vault fields | [Secret providers](secret-providers.md) and [private sign-in actions](settings-panes.md#private-sign-in-actions) |
| A destination for approved file versions and manifests | [Artifact exporters](artifact-exporters.md) |
| A destination for approved traces or metrics | [OpenTelemetry exporters](exporters.md) |
| A theme in Settings › Appearance | [Color themes](themes.md) |
| Help pages under Modules in Documentation and bruk-help | [Help pages](manual.md) |
| A page in Settings › Modules | [Settings panes](settings-panes.md) |
| Agents, composites, workflows or skills for every project's catalog | [Definitions](definitions.md) |
| A tracker for issues or pull requests | [Issue sources](issue-sources.md) |
| A workflow operation | [Step types](step-types.md) and [verifying an interrupted operation](verification.md) |
| Commands, shortcuts, menu items, toolbar buttons or status bar items | [Commands and window chrome](commands.md) |
| Views in popovers, sidebar sections, run tabs or inspector panels | [Views](views.md) |

## The guide

- [The manifest and capabilities](manifest.md)
- [How Bruk loads a module](loading.md)
- [Host services](host-services.md)
- [What Bruk does for every module](host-guarantees.md)
- [Testing and conformance checks](testing.md)
- [Compatibility](compatibility.md)

For tested Rust examples, see [module contributions](../../crates/factory-module-api/tests/example_module.rs)
and [views](../../crates/factory-module-api/tests/views_module.rs). Bruk's built-in
[Claude](../../crates/factory-module-claude), [GitHub](../../crates/factory-module-github)
and [OpenRouter](../../crates/factory-module-openrouter) modules show a complete agent,
issue source and workflow step. Run `cargo doc -p factory-module-api --open` in a Bruk
checkout for the Rust API reference.
