# Building

## Platform targets

- macOS 14 or later. macOS is the only platform the app targets.
- Releases are built for Apple silicon (arm64), signed and notarized. A universal (arm64 and x86_64)
  bundle can be packaged locally.
- The domain and module crates don't depend on AppKit, so CI tests them on Linux. On a pull
  request it tests only the crates the change affects and those that depend on them: the domain
  and module crates on Linux, and on macOS the app's crates and the few domain crates with
  macOS-only code that `scripts/ci-affected-crates.py` names. So most domain and module crates
  run on Linux only. Pushes to `main`, and pull requests that change the workspace's manifests,
  lock file, toolchain or CI setup, test every domain and module crate on Linux and the whole
  workspace on macOS.

## Tools

- Xcode Command Line Tools.
- Rust, at the version pinned in `rust-toolchain.toml`, through `rustup`.
- [Task](https://taskfile.dev), which runs the project's tasks; `task` lists them, and `task ci` runs
  what CI runs.
- The [Native Shell](https://nsh.dev) CLI, only to package the `.app` bundle or run through `nsh`.
  The Taskfile pins its version.
- Python 3, for the CI and release scripts and their tests.

Tests run on [cargo-nextest](https://nexte.st), which `scripts/nextest.sh` downloads at a pinned,
checksummed version, so there's nothing to install for it.

## Build flags

Work that isn't ready to ship sits behind build flags: Cargo features declared in
`crates/factory-flags`, off by default, so release builds hide the flagged areas. `unreleased` turns
them all on for development.

## Tests

Besides unit tests, `factory-app` has headless UI tests that drive the app without a window. Git in
tests, and in anything a test starts, never reads your global or system git config; a test that
needs a git setting sets it in its own repository. Headless tests don't start the system logger;
run from a terminal with `RUST_LOG` set, the app also echoes matching log records to stderr.

Workflow steps, chats and app flows are also tested end to end against Bruk's own agent module
crates, loaded into a real module host with the fake ACP agent standing in for the agents they
install: `factory_modules::testing`, behind `factory-modules`' `testing` feature, which the
runner's, chats' and app's tests turn on. There every agent runs in every sandbox mode, as a step
and as a chat turn, so a change to a module or to the host's policy shows in each agent's results.

## Commits and releases

A commit can carry a `Version-Bump` trailer (`Major`, `Minor` or `Patch`) with one or more
`Changelog` trailers; CI checks them, and releases take their version and release notes from them.
