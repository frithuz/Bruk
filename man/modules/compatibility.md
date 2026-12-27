# Compatibility

## Standalone modules

Bruk checks [`module.json`](manifest.md#native-package-layout) before it runs the executable.
The [startup exchange](protocol.md#before-registration) repeats those checks against the
program's `module.hello` reply. Keep these versions separate.

| Version | What Bruk checks |
| --- | --- |
| Native protocol (`protocol`) | Both sides must offer the same major version. They use the lower minor version. For example, offers of 1.2 and 1.0 select 1.0. |
| Module API (`manifest.api_version`) | Majors must match and Bruk must support at least the requested minor. A host offering API 0.6 accepts 0.5 and 0.6 but refuses 0.7. |
| Module package (`manifest.version`) | You choose this version for your release. It must match the one your executable reports. |
| [Rust SDK](crate.md#standalone-executable) | The SDK release identifies your build dependency. Bruk negotiates the protocol and checks the API independently of the SDK and app releases. |

Protocol minor releases can add compatible fields and features. Breaking changes require
a new major. Use only features both sides offer. List each mandatory feature in both
`features` and `required_features`. If Bruk lacks one, it refuses the package.

If Settings › Modules reports a declaration mismatch, compare the protocol, both feature
lists and the entire manifest in the packaged file with the reply. Only `entrypoint` belongs
exclusively to the package. Rebuild and package both files together, then run the
[conformance checks](testing.md#check-a-standalone-program) on that copy.

## Rust API

`ModuleManifest::new` records `API_VERSION`. During 0.x a minor release can change Rust
trait signatures, so check your implementations when rebuilding. Use constructors and
`with_*` setters for `#[non_exhaustive]` structs and a wildcard arm when matching
non-exhaustive enums.

## Module API 0.11

[Secret providers](secret-providers.md) require `secret.provider.v1` in both
feature lists. Module panes can also request a [private sign-in action](settings-panes.md#private-sign-in-actions)
independently of a provider contribution.

## Module API 0.10

Modules can offer [color themes](themes.md) in their manifest. Protocol 1.0 carries
the declaration. Modules without themes can keep their existing API version.

## Module API 0.9

Declare [agent account methods](agent-providers/README.md#account-lifecycle) to receive
a host-selected account on each operation. Standalone modules must request API 0.9 in
the manifest and register the methods on each provider descriptor. Protocol 1.0 carries
the [account and service context](protocol.md#agent-account-calls).

Providers without a declaration keep their existing single account. The original account
keeps its existing data directory.

## Module API 0.8

The optional [artifact exporter](artifact-exporters.md) adds a separate
`artifact_export` capability and the `artifact.export.v1` feature.
[Workflow Logs](exporters.md#accept-workflow-logs) require the version 2
exporter declaration and `telemetry.export.v2`. Existing modules can retain
their API version and feature lists.

An agent can set the optional `supports_version_choice` capability to let people
[install a version they name](agent-providers/installing.md). It needs no newer API
version: a Bruk that doesn't know it leaves the choice off the agent's page.

An issue source that keeps project access or trusted authors between calls should read them again
when `IssueProject::fresh_access` is set (see [Completed issues](issue-sources.md#completed-issues)).
It needs no newer API version either: a source that ignores the field keeps working.

## Module API 0.7

The optional [OpenTelemetry exporter](exporters.md) adds signal registration,
approved batches, delivery acknowledgements and optional viewer links. A
standalone exporter negotiates `telemetry.export.v1`. Modules without
exporters can keep their existing API and protocol declarations.

## Module API 0.6

Check `ctx.host().provider_logins` before starting an agent or looking for an account.
`ProviderLogins::Isolated` is the default in tests and when the field is absent. Use only
fakes there. In `Private` sessions offer only independent sign-ins. In `Shared` sessions you
can also offer a provider's supported external login. Keep settings and conversations in
module storage in every profile. Mark a shared login with `machine_wide_login` on the
provider and `shared_machine_wide` on its signed-in status. For a link you can detach locally,
set `linked_login` instead. Removing a provider or resetting its settings must leave shared
credentials alone.

## Module API 0.5

[Issue sources](issue-sources.md) declare work kinds and offer filter qualifiers per kind.
Update `filter_qualifiers` to take a `WorkKind` and the comment, label and status methods to
take a `WorkTarget` in place of a number. An issue-only source can keep the descriptor defaults
and use `target.issue_number()?` in those methods.

Sources that offer pull requests declare `WorkKind::PullRequest` and implement
`list_pull_requests`. The new `tracker_states` and `lookup_work` methods provide state choices
and individual reads. Each of these three methods defaults to an unsupported-operation error.
