# Building

## Platform targets

- The app targets macOS 14 or later on Apple silicon (arm64).
- The standalone `bruk-verify` tool also runs on Linux (x86-64 and arm64).
- The macOS app and standalone verifier are signed and notarized.
- Every pull request and push to `main` runs workspace Clippy and the full test suite on macOS.
  Linux runs the platform-independent lint checks, Clippy for the domain and module crates
  to cover their Linux-specific code, and the core telemetry tests without the optional
  exporter. Both platforms exercise Langfuse artifact
  publishing with the RustFS binary pinned by pnpm. The tests start a loopback
  server on a temporary volume with disposable credentials and use the system
  curl with SigV4 support to retrieve and verify the copies independently.

## Build identity

`channels.json` defines both identities. The checked-in `build-channel` selects Dev for Cargo
and Native Shell, independently of optimization, version and `unreleased`. The release job
stamps its disposable checkout before building Bruk, including official prereleases.
Use `bash scripts/channel.sh validate dev` after `pnpm install` to check both identities
and the selected configuration with the pinned jq before compiling. Only the release job
runs `bash scripts/channel.sh stamp-release`, after stamping the release version.
To inspect the signed app without launching it, run
`pnpm exec bash scripts/bundle.sh verify dev ".nsh/out/Bruk Dev.app"`. It prints the
verified executable path. For a bare build use
`pnpm exec bash scripts/bundle.sh verify-image dev target/debug/factory-desktop`.
Keep the checked-in Native Shell settings aligned with Dev. Its bundle has no update feed,
doesn't restore window bounds and uses the Dev identifier for ad hoc signing or the optional
**Bruk Local Dev** certificate. Use `pnpm -C scripts macos:setup-dev-cert` for a stable local signature.
The [manual](../man/about/bruk-dev.md) covers profiles, folder ownership and account sharing.

## Testing Bruk from a workflow

Use `pnpm test:self-host` from a shell step or fake agent in a prepared checkout.
On first use the Rust launcher builds an ad hoc signed Dev package. The build and
snapshot share a lock. A receipt ties the bundle to this checkout and its inputs.
A missing receipt, stale sources or changed bundle stops launch. Pass `--build` to
replace an old Dev package. The launcher discards build output to keep local
paths and credentials out of workflow logs. For build diagnostics, run
`pnpm package` in a local terminal. Each launch runs a
private copy against a temporary home, a separate Git repository, fake providers and in-memory
secrets. The child mounts the desktop on a headless engine, starts a workflow and checks
its saved result and history. The final JSON line reports the channel, temporary profile,
PID and result. The path is diagnostic and goes away after shutdown.

Use `--feature` for offline feature development or `--artifacts` for the
[two-slice artifact cycle](../examples/artifacts/README.md). Both block IP networking.
Use `--telemetry` for the [fourteen loopback routes and failure cases](../scripts/telemetry/README.md).
It prints one JSON object keyed by case after all cases pass. Each of these three
options requires its own run. For workflow and chat trace actions without contacting
a viewer, use `--trace-links` alone or with `--modules`.

Pass `--modules` to check all thirteen native contribution points in the packaged Dev
process. The launcher requests fixed offline fixtures over the private acknowledgement
pipe. It accepts no package or executable from the caller. Both packages use the same
signed peer from the private app's `Contents/Helpers` directory. Release omits the peer.
The first checks one registration and one effect per command and step. The second
exercises ZIP installation, inherited and expanded access, failed registration,
bounded restarts and quit with a hung process group. The
launcher checks that the recorded processes disappear after the desktop exits. The
matched in-process and SDK tests in `native_services` and `native_sessions` cover real
provider adapters with fake upstreams.

Use `--timeout 120` to change the default 90-second launch-through-exit limit per
desktop. Positive fractional seconds are accepted. Packaging has
a separate 30-minute limit. Stop the step to cancel it. For an interactive launch use
`pnpm package:run`. A fresh session isolates cooperating copies. Use a disposable macOS user
or VM for untrusted code and for testing Release. Quit older builds before opening any of their
folders since they may ignore locks.

Before shipping, check Dock and menu identities, notification routing and window restoration
with Bruk and Bruk Dev side by side in a disposable account. The publishing job requires
Developer ID, notarization and the configured updater keys.

## Tools

- Xcode Command Line Tools.
- [pnpm](https://pnpm.io) 12 switches to the version pinned by `packageManager` in `package.json`.
  The workspace pulls npm packages and Rust crates from the Frithuz registry. Sign in with
  `pnpm login --registry=https://registry.frithuz.dev/` so pnpm can use the same credential
  for both `/npm/` and `/cargo/`.
  Run `pnpm install` for setup. It downloads the Node.js version pinned by
  `devEngines.runtime` and checks the platform archive against the checksum in
  `pnpm-lock.yaml`. You don't need a separate Node.js installation.
  It also installs Rust at the version
  `rust-toolchain.toml` pins, with rustfmt, clippy and the standard library for Apple silicon, so
  rustup isn't needed. It checks the crates `Cargo.lock` locks against their checksums and links
  them where Cargo builds them from offline. And it installs the tools
  `package.json` lists, from their publishers' releases, with each download's checksum in
  `pnpm-lock.yaml`: [cargo-nextest](https://nexte.st), which runs the tests,
  [bats](https://bats-core.readthedocs.io), which runs the Bash script tests,
  [cargo-about](https://github.com/EmbarkStudios/cargo-about), which lists the app's crates and
  their licenses as it's built, [cargo-deny](https://github.com/EmbarkStudios/cargo-deny), which
  checks those licenses, and sccache, git-cliff, zizmor and jq. It also installs the [Native Shell](https://nsh.dev) CLI, which
  packages the `.app` bundle (`pnpm package`) and runs the app through nsh (`pnpm -C scripts dev:nsh`), from
  nsh's GitHub release: `ghReleaseTools` in `pnpm-workspace.yaml` names the asset, and pnpm keeps
  the runtimes nsh looks for next to it.
- pnpm links the [Perfetto skill](https://perfetto.dev/docs/getting-started/using-ai) into
  `.agents/skills/perfetto`. Use `pnpm perfetto:update <version>` to move it with the CLI.
  Perfetto publishes the skill under a separate Git ref, so `pnpm update --latest` can leave it
  behind. The Update Perfetto workflow checks weekly and proposes both pins in one pull request.
- The nsh CLI in `package.json` (`gh-release:longbridge/nsh@<version>`) must match the single
  copy of `nsh-core` in `Cargo.lock`. The tasks that run nsh through `scripts/nsh-cli.sh`,
  `pnpm -C scripts lint:nsh`, `pnpm pipeline` and CI reject a mismatch or duplicate. To upgrade nsh,
  change the crates in `Cargo.toml` and the CLI in `package.json` together. Move the
  versions in `crates/factory-nsh-runners/Cargo.toml` along with them, or it keeps the old nsh
  locked beside the new one. Run `pnpm install`. If `Cargo.lock` still names the old nsh crates, move
  `.pnpm/crates/config.toml`, which keeps Cargo to the vendored crates, aside while `pnpm exec cargo
  metadata` locks the new ones, put it back and run `pnpm install` again. `pnpm update` on the nsh
  crates alone can leave two versions of nsh locked. nsh builds the app through a workspace it
  writes, in `.nsh/rust-describe` to package it and in `.nsh/rust` to run it, which needs crates the
  app doesn't, for nsh's hosts on every platform. Cargo takes every crate in this repository from the
  ones pnpm vendors, so `factory-nsh-runners` locks those too, and the tasks start the workspace's
  `Cargo.lock` from the repository's (`scripts/nsh.sh`). After moving nsh to another version, run
  `pnpm package` so nsh writes its workspace, then `pnpm exec bash scripts/sync-nsh-runners.sh`, which
  rewrites that crate from it. Run `pnpm install` again to vendor any changes. The sync script's
  `--check` option compares the generated dependencies with the runner manifest.

`pnpm run`, `pnpm exec` and pnpm pipelines put the managed `node` on `PATH`.
Subprocesses inherit it, including the tools that Rust tests launch. The CI
setup action also puts `node_modules/.bin` on `PATH` for later steps.
A standalone JavaScript protocol example launched directly with
`#!/usr/bin/env node` needs `node` on the caller's `PATH`. Use `pnpm exec` in a
prepared checkout or provide Node.js on the machine running a copied example.

The root [package.json](../package.json) holds everyday commands and the commands in the
module guide. Private workspace packages own the checks for their crates, the standalone
SDK examples and [repository tooling](../scripts/package.json). They share the root's
toolchain and tools. `pnpm run` lists the local scripts and `pnpm -C scripts run` lists
the tooling scripts. Pass arguments directly, as in `pnpm -C scripts lint:commits main..HEAD`.
Cargo runs with the same tools through `pnpm exec`. Without pnpm's vendored crates,
Cargo reads the Frithuz index directly and needs its own credential. Use
`cargo login --registry frithuz` or set `CARGO_REGISTRIES_FRITHUZ_TOKEN`.

In the main checkout, `pnpm install` also includes [the project's Git hooks](../etc/git/config)
in the local Git configuration. With a Git that supports configuration-based hooks,
`git hook list pre-commit` lists both `clippy-fix` and `zizmor`.
Existing checkouts can run `pnpm run postinstall` if pnpm skips an up-to-date install.

Before a commit, rustfmt formats the workspace crates with staged Rust sources or crate
manifests, and Clippy checks all their targets. As in CI, any warning blocks the commit. Clippy
applies its automatic fixes only when that check fails, because a fix pass rechecks the workspace
crates they depend on. Both tools can edit a whole crate, so the hook stops before touching a
crate with unstaged Rust changes. If it makes edits, review and stage them before retrying the
commit. The hook leaves the index alone. `pnpm lint:fix` applies both tools to the whole
workspace, including unstaged changes.

Before each commit, `pnpm zizmor` audits GitHub Actions workflows and composite actions in
the current checkout. A failed audit blocks the commit.

Each [pipeline](../pnpm-workspace.yaml) runs its tasks in the selected packages that
define them. For example, `pnpm telemetry` checks both the exporter and the client.
`pnpm --filter @bruk/langfuse run test:telemetry` selects the exporter alone. Filtered
runs and pipelines follow `dependsOn`. The `test-macos` pipeline shares one build of the
standalone examples across the SDK and conformance checks. The job sets `BRUK_TEST_MODULES`
to a fresh path for that build so parallel checks use the same executables.

`pnpm pipeline` performs a frozen install and selects projects affected since
`origin/main`. The root lists the private packages as `workspace:*` development dependencies
so a change inside any of them triggers the repository checks. Keep that list in sync
when adding a package. Cargo tracks the Rust dependencies separately. CI uses `--full`
to cover every package even on an unchanged checkout. Use `--dry-run` to inspect the plan
without installing or running it. The five checks in `lint-checks` cache successful results
across pipelines. They run from the root so their inputs can include files from every
package. Keep those inputs in sync with the files each check reads. Use `--no-cache`
to run every selected check again. pnpm marks pipelines experimental.

Tasks that invoke Cargo share one slot across worktrees using the same pnpm state
directory. Include new Cargo tasks in the `cargo` group, even when a test script starts
Cargo indirectly. `pnpm tasks status` shows the queue. Direct Cargo invocations bypass it.

The default pipeline targets a macOS development checkout. CI also runs Linux checks,
selects a commit range and audits workflows with a GitHub token. Checks that need a
packaged app, the Collector or a live service are opt-in.

On pushes to `main`, `lint-checks`, `lint-linux` and `test-macos` publish
[pipeline runs](https://registry.frithuz.dev/-/pnpr/v0/pipeline) to the Frithuz registry
using `PNPR_TOKEN` from the `CI Cache Write` environment. The summary
and task events include failed checks. Pull requests skip reporting. A missing token on `main`
or a failed upload produces a warning and leaves the pipeline exit status unchanged.

`pnpm add rust@<version>` moves the Rust version, in `rust-toolchain.toml`. `pnpm outdated` lists
the Rust release and the crates that have newer versions, and `pnpm update crate:<name>` updates a
crate in `Cargo.lock`. Add a crate with `pnpm add crate:<name>` from inside the member crate's
folder: it fails at the workspace root, which is a virtual manifest with no package of its own.
pnpm's Cargo support is experimental and may change what it writes, so its version is pinned exactly
and moved on purpose.

## Release builds

Both packaging paths request an intermediate ad hoc signature with `--sign -` so the strip
script can preserve its metadata. Dev and Release each sign the finished bundle separately.
Release discards nsh's preliminary archive and generates the update manifest from a fresh
archive of the signed, stapled app. Each GitHub Release also includes the packaged app's
CycloneDX SBOM and its SHA-256 checksum. The release check saves the JSON it validated from
`Bruk sbom` so the download matches the inventory embedded in that build.

The workflow builds `bruk-verify` on a native runner for each platform. All three runners
test the final binary against the same offline exports before computing its SHA-256 checksum.
The release job checks all six checksums and requires the signed update manifest before
changing a draft.

Cargo's release profile strips debug info, and the profile nsh packages the app with strips the
symbol table too. On macOS rustc does both with the toolchain's `rust-objcopy`, and only warns if
that can't run, as Rust 1.100's couldn't
([rust-lang/rust#164063](https://github.com/rust-lang/rust/issues/164063)). So before the app is
signed, the packaging tasks and the release workflow strip its executable again with Xcode's
`strip`, and fail if it still has debug map entries (`scripts/strip-macos-app.sh`).

## Internet Access Policy

`assets/InternetAccessPolicy.plist` is the Internet Access Policy Little Snitch shows for Bruk's
connections: why Bruk makes each one and what denying it costs. The packaging tasks and the release
workflow copy it to the bundle's `Contents/Resources` before the bundle is signed
(`scripts/add-internet-access-policy.sh`). Little Snitch only reads the policy of an app with an
Apple-issued signature, so a local build, signed ad hoc or with the self-signed "Bruk Local Dev"
certificate, doesn't show it: check it on a prerelease or an Apple Development build.

A host added to a built-in module's network capability, or to the updater's `NETWORK_HOSTS`, needs
an entry in the policy, and a host they drop needs its entry removed. `pnpm test:ui
internet_access_policy::` fails until the two agree. The agents, git and gh
run as programs of their own, so their connections aren't Bruk's and the policy doesn't list them.

## Disk image

The release workflow builds the DMG with `scripts/make-dmg.sh`, which works on a local build too:
`bash scripts/make-dmg.sh ".nsh/out/Bruk Dev.app" dist/Bruk.dmg` after `pnpm package`. Its window
follows the app icon: Applications sits at the top as the sun that grows the forest, the icon's
chevrons point up to it, and Bruk.app stands below as the trunk, among the trees.
`scripts/dmg.swift` renders the volume icon and uses one layout to draw the background and write
the Finder window settings and icon positions to `.DS_Store`. To preview the artwork in an empty
directory without building an image, run
`swift scripts/dmg.swift stage <directory> Bruk assets/icon.png`. Finder draws icon labels in black
over a background picture, in Dark Mode too, so the picture stays light under them. Finder's path
bar and status bar, which some people show in every window, cover the bottom of the window, so
Bruk.app's label and the caption stay clear of it.

The release runner can't attach a disk image, so the script mounts nothing. `hdiutil create
-srcfolder` copies the staging folder into a raw HFS+ image, `.DS_Store` included, which `diskutil
image create from` leaves out. It doesn't copy the folder's own custom icon flag, which the volume
icon needs. The Swift tool's `set-icon-flag` command locates the root folder in the HFS+
catalog and sets that flag before diskutil compresses the image.

## Licenses

`factory-licenses`' build script makes the notices Bruk › Licenses… shows and `<binary> license`
prints (see [Architecture](architecture.md)): it runs cargo-about to list the crates the app is
built with and their licenses, reads the standard library's notices from the toolchain, and reads
the licenses of what the crates embed. It takes pnpm's cargo-about from `node_modules/.bin` even
outside `pnpm`, so rust-analyzer's builds have it too.

The same build script embeds one inventory as CycloneDX 1.6 and SPDX 2.3 JSON for the
Licenses window and `<binary> sbom`.
It matches the licensed crates to the app's frozen Cargo tree (normal and build dependencies,
all features for the target) and takes archive checksums from that workspace's lockfile. This
keeps other runners and test dependencies out of the inventory. The version comes from
`nsh.json`, which the release stamps even when the runner's own version stays at 0.0.0.
The SPDX document records the licenses Bruk uses as `licenseConcluded`. Its creation time
and unique namespace are set once during the build. The license tests validate it offline
against the [SPDX 2.3.1 schema](https://github.com/spdx/spdx-spec/blob/v2.3.1/schemas/spdx-schema.json)
and compare the two inventories and dependency graphs.

Release and CI builds fail if the SBOM cannot be generated or the notices are incomplete.
The checks catch missing tools and license files, including when a crate ships its own license
but cargo-about lists it with the standard text. Other builds warn and report missing items in
the app. None of this pins a crate's version or the words of its license, so updating
dependencies or the toolchain fails a build only when a notice really can't be made.

Each message says what to do. A crate whose license files cargo-about can't read, a new one or one
whose update renamed them, gets them named in `crates/factory-licenses/build/clarify.rs`, by their
paths in the crate's package (in `.pnpm/crates`).

CI's checks run `pnpm -C scripts lint:licenses` (`cargo deny check licenses`), which fails on a crate under a
license `deny.toml` doesn't allow. Allowing another is a decision to make on purpose, in
`deny.toml` and `crates/factory-licenses/about.toml` together. That check sees the workspace's
crates; the crates nsh adds for the app it packages are checked against the same list as the
packaged build lists them, and the release workflow checks that the packaged binary prints them,
the standard library's notices, what the crates on its list need, and an SBOM for that runner
and release. Run `pnpm exec bash scripts/bundle.sh licenses` for the signed Dev bundle,
or pass the executable path and an optional timeout in seconds. Set `RELEASE_VERSION`
to check the app version and `BRUK_RELEASE_SBOM` to save the original CycloneDX bytes
after validation.

## Build flags

Work that isn't ready to ship sits behind build flags: Cargo features declared in
`crates/factory-flags`, off by default, so release builds hide the flagged areas. `unreleased` turns
them all on for development.

## Tests

Run the workspace with `pnpm test`. For one crate, use
`pnpm exec bash scripts/nextest.sh -p factory-manual`. The Rust test scripts use nextest so
each test runs in its own process, including UI flows that change global state.

Besides unit tests, `factory-app` has headless UI tests that drive the app without a window. Git in
tests, and in anything a test starts, never reads your global or system git config; a test that
needs a git setting sets it in its own repository. Headless tests don't start the system logger;
run from a terminal with `RUST_LOG` set, the app also echoes matching log records to stderr.

Most of the time goes to building. Every test binary that uses the app links all of it, so
`factory-app`'s flows are the modules of one binary, `tests/flows`: add a module there rather than a
file beside it. Leave `CARGO_INCREMENTAL` unset, with sccache too: Cargo then rebuilds only what an edit
changed.

Nextest budgets one test slot per logical CPU in CI and two fewer locally, with at least one
slot. `NEXTEST_TEST_THREADS` or `--test-threads` overrides that budget for a run. The limit applies
to each nextest invocation. Cargo build jobs and threads inside a test are separate.

The scheduling rules live in `.config/nextest.toml`. Give tests that use several CPUs extra
slots, group tests that compete for the same resource, and start long waits early. For example,
tests that call `package_example` share Cargo's build lock and belong in the `cargo` group.

`pnpm test` writes `junit.xml` and `trace.json` to `target/nextest/local/` and Cargo's build
report to `target/cargo-timings/cargo-timing.html`. The `verbose` and `debug` profiles write
their own reports under `target/nextest/<profile>/`. Use `--profile timings` to finish the
whole suite even after a failure.

CI's macOS job builds the workspace and its tests once, and the help and startup checks run the
executables from that build. Cargo reuses a crate only when its features and profile match, and
`-p` can select fewer features than `--workspace`. So a check that follows the build selects its
target through `--workspace`, and the job sets debug info on the dev profile, which the test
profile inherits. The build has the test hooks turned on. `pnpm -C scripts lint:desktop` checks the app
without them.

GitHub Actions keeps test timing artifacts for 90 days so you can compare runs across revisions.
Download JUnit reports and Perfetto traces from the workflow run's artifacts. Each nextest
invocation in a job uses a separate profile in `.config/nextest.toml` so the reports can
coexist under `target/nextest/<profile>/`. A failed run can have partial results.

- `macos-test-timings-<attempt>` includes the workspace, headless help, desktop help
  and native SDK archive delivery reports, plus `cargo-timing.html` for the workspace build.
- `linux-test-timings-<attempt>` covers licenses, core telemetry, Langfuse and Langfuse S3.
- `release-test-timings-<platform>-<attempt>` covers the verifier on each release platform.

JUnit records individual test durations and reasons for skips. Open `trace.json` in
[Perfetto](https://ui.perfetto.dev/) to see which tests ran together and when slots sat idle.
Each row represents a nextest slot. To query the same trace with SQL, use
`pnpm exec trace_processor target/nextest/local/trace.json`. The `perfetto` command records
new traces. Nextest traces cover test execution only. The registry's task durations also
include time waiting for pnpm's Cargo slot.

The test scripts enable [nextest recording](https://nexte.st/docs/features/record-replay-rerun/).
The recording includes captured output and stays in nextest's local store. Replay a local run
with `NEXTEST_USER_CONFIG_FILE=.config/nextest-record.toml pnpm exec cargo nextest replay -R <uuid>`
using the UUID from JUnit. CI uploads only the reports and traces, which can include failure
descriptions.

GitHub sometimes has no macOS runner to give a job and cancels it after about 15 minutes. The Retry
macOS workflow asks again, up to five attempts in all, unless the branch has a newer run.

Use `pnpm test:scripts` for the Bats and Rust script tests. The default pipeline runs
the Rust portion with the workspace tests. `pnpm test:native-modules` shares one frozen
build of the standalone examples between the SDK host and conformance checks.

The Documentation flows exercise the reader against the installed catalog. The stdio checks
compare the headless and desktop executables' responses with the Rust catalog and Markdown.
Use `pnpm -C scripts test:help EXECUTABLE VERSION` to check another build. On macOS,
the opt-in `pnpm pipeline manual` reuses one disposable Cargo target as the manual changes.
This catches stale pages, headings and search results in both consumers. Use
`pnpm pipeline manual --full` when the checkout matches `origin/main`.

Native checks still need a Mac with a display. `scripts/check-packaged-manual.sh` starts an isolated copy
with network and checkout access denied for checking focus, scrolling and the clipboard,
then checks the same executable over stdio after the desktop quits.

A UI test acts on the screen as its last look showed it, and the engine takes the step without
answering, so work that ends and draws that part of the window again in between leaves the step on
a view that has gone. The start helpers in `tests/flows/common` give an `App` whose steps first wait for
the app to be idle, with nothing in its Bruk's work in flight busy, and for it to draw what that
work changed (`App::wait_until_idle`; see [Architecture](architecture.md#work-in-flight)); a wait
that runs out names what is still busy. Its failed waits also say when the step before them went
to a view that has gone. Work parked on something outside the app doesn't hold a step up: a step's
process, an agent replying, a gate waiting for a person. Such work can end as a step goes, so a
test holds it at a gate of its own while it acts. A test's fake that holds a call on purpose waits
in `factory_store::wait_outside`, which parks the work that made the call; where it can't (a module
host held starting, which the jobs waiting on it keep busy), the test acts with the `_now` steps.
A test reads what the app saved only once it is idle, its runs' histories and chats included.

Waiting covers the test's own steps, not a person's: someone presses as work lands. So a part of the
window draws again only what changed in what it shows. It reads Bruk's state through `computed`,
narrowed to what it shows; it keeps a list's rows by key with `each`; and it changes text and
styles in place rather than drawing itself again. `App::keeps_pressables` checks this. It notes
the views that take presses inside a part of the window, lets a change that the part doesn't show
land, and fails, naming each view, if any of them was drawn again or taken away. Steps that press
as such a change lands use the `_now` forms, and they stay reliable under the stress runs.

Each Bruk also says what it applied as it lands, as an `AppEvent` (see
[Architecture](architecture.md#app-events)): a run saved as it ended, the module host started and
its agents named, an agent's check landed, a label changed on an issue, a chat turn's end, settings
saved, a module's view drawn. `wait_for_event` in `tests/flows/common` waits for one, an event that came
already counting, then lets the engine finish the change it came with, so the test's copy of the
screen shows it; `wait_for_run_saved` waits for a run's. Wait for an event where the screen shows
the work's end before it's done, or doesn't show it at all: a stopped run's row reads Stopped before
the run is saved, and an agent's check, a label taken off an issue or a module host starting may
change nothing on screen. Wait for something on screen where that is what the test checks: a
banner, a status line, the text of a view. A test doesn't read the database or a fake's log to learn
that work an event names ended; it waits for the event, and reads them after it for what they hold.

Workflow steps, chats and app flows are also tested end to end against Bruk's own agent module
crates, loaded into a real module host with the fake ACP agent standing in for the agents they
install: `factory_modules::testing`, behind `factory-modules`' `testing` feature, which the
runner's, chats' and app's tests turn on. There every agent runs in every sandbox mode, as a step
and as a chat turn, so a change to a module or to the host's policy shows in each agent's results.

To reproduce intermittent failures locally, `pnpm test:stress` runs test binaries
over and over (`--count`, 10 by default), several copies side by side (`--copies`, 4), as a busy
machine would, then lists the tests that failed and how often. With no arguments it stresses
`factory-app`'s test binaries; others are picked as `cargo nextest run` takes them, as in
`pnpm test:stress -p factory-app -E 'test(/^workspace_page_flows::/)'`. It also turns on timing jitter:
`factory-store`'s `testing` feature, which `factory-app`'s tests build in, pauses for a few
milliseconds where work hands what it did to the UI thread, so a race a test loses once in a
thousand runs it loses often. Each test process picks a seed and prints it, which shows with a
failed test's output and in the list, and `BRUK_JITTER_SEED=<seed>` replays its pauses.

`clippy.toml` bans `std::thread::sleep` and `SystemTime::now`: a test waits for an event instead,
and the time comes from a clock (`factory_types::system_time_now` reads the system's). Where real
time has to pass, or a clock of its own reads the system's time, an `#[allow]` says why.

## Commits and releases

Each push to `main` runs Lint and Test in the CI workflow. At 11 PM New York time each night,
Release checks the latest CI run for the exact commit it would build. If CI passed and the
draft needs an update, Release queues the macOS build. A manual release cancels any queued
or running nightly or manual release. Publishing a draft creates the tag without starting
another Release run.

A commit can carry a `Version-Bump` trailer (`Major`, `Minor` or `Patch`) with one or more
`Changelog` trailers. CI checks them. Both nightly and manual runs use the highest `Version-Bump`
since the previous release and generate release notes from the `Changelog` trailers. Both skip
the release if no commit requests a bump. Manual runs default to a draft and can publish it
immediately if requested.

The previous release is the highest stable `vX.Y.Z` tag the commit reaches, or the highest prerelease
tag while there's no stable one (`scripts/compute-previous-tag.sh`), so a prerelease's bumps count
again in the next stable release.

The app updates from the release GitHub marks as latest. When the workflow publishes a release, it
marks it latest only if it's stable and newer than every other published release. A draft
published by hand is marked as GitHub's Set as the latest release box says, so leave that off for
an older version. Keep a draft's tag as it is when publishing it: its `latest.json` names the
archive's URL under that tag, and the app takes the manifest's signature from the same release.

The release workflow needs these Actions variables and secrets. The build job runs in the
`Mac App Signing` environment, and the jobs that read and write GitHub Releases in `GitHub Release`;
each value can be set on the environment or on the repository.

- `Mac App Signing`:
  - `CERTIFICATE_P12` and `CERTIFICATE_PASSWORD` (secrets): the Developer ID Application
    certificate as a base64 `.p12`, and its password. `SIGNING_IDENTITY` (variable) names it for
    `codesign`.
  - `API_KEY_P8` (secret), `API_KEY_ID` and `API_ISSUER_ID` (variables): the App Store Connect API
    key that notarizes the DMG.
  - `UPDATER_PUBLIC_KEY` (variable) and `UPDATER_SIGNING_KEY` (secret), required: the key pair from
    `nsh keygen` that update manifests are checked against and signed with. The job fails before
    packaging without either. The public key stays out of the repository: the job writes it into
    `nsh.json`, and the app reads it from the `nsh-updater.json` that `nsh package` makes from
    that.
- `GitHub Release`: `RELEASE_TOKEN` (secret), a token that can create, edit and publish releases.
- Jobs that set up Rust use `PNPR_TOKEN` (secret) to read npm packages and Rust crates from
  registry.frithuz.dev and access sccache when enabled. Jobs without a token, including fork
  pull requests, use npm and crates.io directly and skip remote sccache.

The app checks each update's manifest against the key it was built with, and requires the new app to
satisfy its own designated requirement, which names its identifier and the Developer ID team that
signed it. So an installed app keeps the key and the team it shipped with. After changing
`UPDATER_PUBLIC_KEY`, older installs refuse new manifests unless one more release is signed with the
old key; after changing the signing team, they refuse the new team's apps. Either way, people can
reinstall from the DMG.
