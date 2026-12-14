# Compatibility

- The crate follows semver, and each manifest records the `ApiVersion` it was built against. Bruk
  loads a module when the major versions match and the module's minor version isn't newer than
  Bruk's. This check applies to the manifest. During 0.x a minor version can change Rust trait
  signatures, so check the implementation when rebuilding a module.
- Types that may grow are `#[non_exhaustive]`. Build structs with their constructor and `with_*`
  setters rather than struct literals, and give every `match` on an API enum a wildcard arm.
- Every type that crosses the boundary is `Serialize + Deserialize`, and new fields have defaults,
  so the same API can later be offered to modules running in their own process.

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
