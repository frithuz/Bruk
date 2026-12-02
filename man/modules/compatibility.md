# Compatibility

- The crate follows semver, and each manifest records the `ApiVersion` it was built against. Bruk
  loads a module when the major versions match and the module's minor version isn't newer than
  Bruk's. Minor versions only add: new contribution points (as `Module` methods with defaults), new
  services, new optional fields and new enum variants.
- Types that may grow are `#[non_exhaustive]`. Build structs with their constructor and `with_*`
  setters rather than struct literals, and give every `match` on an API enum a wildcard arm.
- Every type that crosses the boundary is `Serialize + Deserialize`, and new fields have defaults,
  so the same API can later be offered to modules running in their own process.
