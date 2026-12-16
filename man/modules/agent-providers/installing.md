# Status, installing and updating

`status` reports an `AgentStatus`: whether the agent is installed (`InstallStatus`), whether it is
signed in (`AuthStatus`) and, when that sign-in can't be proved before a session uses it, what to
do when it's refused (`sign_in_unverified`, since API 0.3; see
[Signing in](signing-in.md)), the models and effort levels it offers, and any warnings. Bruk calls it
whenever it needs to know (at launch, when the agent is added or its module turned on, when its
page opens, on Check Again, after an install, sign-in or settings change, when a chat or held run
its last call locked is opened, and at once when a session or turn finds it signed out), off the UI
thread, and ignores answers that come back after a newer call, so it can run probes, such as
opening a session to read what the agent offers (see [Agent settings](settings.md)). The models and
effort levels fill the agent's pickers, and what the call found, those lists included, is saved for
the agent's row in Settings › Providers.

What the last call found also decides whether chats with the agent take messages, whether workflow
runs with a step ahead that uses it go on, and whether workflows that use it start new runs. While
it says the agent isn't installed (or is installing, or failed to install) or
`AuthStatus::SignedOut`, those runs stop before their next step and wait there for Resume, and until
a later call finds the agent ready, those chats need sign-in and send nothing and those workflows
start no new runs; `AuthStatus::Unknown`, or a call that fails, leaves them alone. Once the models
list isn't empty, a chat on a model that isn't in it is frozen, and so is a run with a step ahead on
one, so list every model the agent takes, or none: an empty list leaves every model unknown rather
than gone.

When the agent isn't installed and the module can install it, return
`InstallStatus::NotInstalled` with a `DownloadPreview`: what will be downloaded, from where, how
big it is and under which license. Bruk shows it before the first download. Without one, the
agent's page says Bruk can't install the agent itself.

```rust
InstallStatus::NotInstalled {
    download_preview: Some(
        DownloadPreview::new(&latest.package, &latest.version, &latest.url)
            .with_estimated_size_bytes(latest.size)
            .with_license_name(&latest.license),
    ),
}
```

`install_or_update` gets an `InstallRequest` (install or update to the latest, install an exact
version, or only check for an update) and returns the new `InstallStatus`. Bruk calls it only when
people press *Download and Install*, *Update to* a version, *Install This Version*, *Check for
Updates* or *Try Again* on the agent's page, so nothing installs or updates by itself, and Cancel
fires its token. Report progress as you go; Bruk throttles what it shows. A module that keeps earlier
versions in `data_dir` can also offer `pin_version` and `rollback_version` (and sets
`supports_version_pinning` and `supports_rollback`).

A module that can install any version published, not only the latest, can set
`supports_version_choice`. The page then has a box to type a version in, before the first install too,
and *Install This Version* sends what was typed as `InstallRequest::InstallVersion`. Check it,
install that version and pin the agent to it. If that fails, return an error that says why, and
leave the installed version and any pin as they were.

## Agents from the ACP Registry

`factory-acp` installs the agents the [ACP Registry](https://agentclientprotocol.com) distributes
as binaries (including Claude's `claude-acp`), so an agent module only
names its registry entry and forwards the calls:

```rust
use factory_acp::{
    install::{BinaryAgentInstaller, BinaryAgentSpec},
    registry::{RegistryClient, RegistryRefresher},
};

let registry = Arc::new(RegistryClient::new());
let installer = BinaryAgentInstaller::new(
    BinaryAgentSpec::new("claude-acp", "Claude").with_estimated_download_bytes(202 * 1024 * 1024),
    registry.clone(),
);
// In Module::init: fetch the registry now, then every hour. Drop it in Module::shutdown.
let refresher = RegistryRefresher::start(registry, ctx.clone());

// status, install_or_update, pin_version and rollback_version forward to the installer:
let status = AgentStatus::new(installer.status(ctx), auth);
// open_session starts the current version, and keeps its lease while the agent runs:
let launch = installer.launch(ctx)?;
let agent = launch
    .process_spec()
    .with_current_dir(&request.working_dir)
    .with_env_mode(ProcessEnvMode::Session(request.env_token.clone()));
```

- **The registry** lists only each agent's latest version. `RegistryRefresher` fetches it when the
  module starts and every hour after (5 minutes after a fetch that fails), and the client keeps the
  last copy in the module's cache folder and uses it when the registry can't be reached. When the
  copy's version isn't the one installed, `status` reports it as `available_update`, which the
  agent's page offers as *Update to* that version; *Check for Updates*
  (`InstallRequest::CheckForUpdate`) fetches the registry first. Nothing updates by itself, and an
  install or update fetches the registry again before it downloads anything.
- **Before the first install**, `status` is `NotInstalled` with a `DownloadPreview` of the archive
  for this Mac (`darwin-aarch64`): where it comes from, the estimated size, and the vendor's
  license or terms, which Bruk links rather than ships.
- **Installing** downloads the archive through `download_file` with the registry's SHA-256, checks
  it again before unpacking, and unpacks it whole into `<data>/versions/<version>/`, so files the
  program runs from beside it stay together. Entries without a SHA-256 aren't installed, and an
  archive with an entry that would land outside its folder is refused.
- **Updates** install beside the current version, which stays usable meanwhile; the next session
  starts the new one. An agent pinned with *Keep This Version* (`pin_version`) stays on its
  version: the page says the update is there but held back, and *Let It Update* unpins it. The
  previous version is kept for `rollback_version` (*Go Back to* that version, which asks first and
  pins it, so updates leave it there until it is unpinned), and older ones are pruned once no
  session holds their lease.
- **Failures** show as `InstallStatus::Error`, with `retryable` set when trying again might work and
  the version that still works, if any.

Claude’s module requests network access for the registry and GitHub’s download hosts.
Antigravity uses the same binary installer with Google’s Apple silicon CLI release manifest,
the SHA-512 digest it publishes and its Google Cloud Storage archive. A separate
`VersionStore::in_folder("cli")` keeps CLI installs and version pins independent of the
previous standalone distribution. Both providers support version pinning and rollback.

## Agents from npm

Some agents are only published on npm (Codex's `codex-acp`). `NpmAgentInstaller` installs those
with pnpm and starts them with Node.js, and gets both from a `Toolchain`:

```rust
use factory_acp::{
    install::{NpmAgentInstaller, NpmAgentSpec},
    toolchain::Toolchain,
};

let installer = NpmAgentInstaller::new(
    NpmAgentSpec::new("codex-acp", "Codex")
        .with_estimated_download_bytes(160 * 1024 * 1024)
        .with_component("Codex", "@openai/codex"),
    registry.clone(),
    Arc::new(Toolchain::new()),
);
// status, install_or_update, pin_version and rollback_version forward to it, as above.
// launch() gives Node.js, with the package's entry point as its first argument:
let launch = installer.launch(ctx)?;
// The settings page shows its sections and passes their buttons back:
let schema = installer
    .settings_sections(ctx)
    .into_iter()
    .fold(schema, SettingsSchema::with_section);
if let Some(outcome) = installer.invoke_setting_action(ctx, action_id) {
    return outcome;
}
```

- **Node.js** is the user's when it's Node.js 22 or later. It's looked for on the login shell's
  `PATH` and in the folders Homebrew, MacPorts, nvm, fnm, Volta, mise, asdf and nodenv use. Each
  candidate is run from Bruk's folder, so a repository's `.nvmrc` or `.node-version` doesn't
  change which version a shim picks, and asked for the real binary behind it, which Bruk then runs
  directly. Otherwise Bruk downloads the latest LTS release from nodejs.org, checked against the
  release's `SHASUMS256.txt`.
- **pnpm** is the user's when it's pnpm 12's native binary. Corepack's shims (a real path in a
  `corepack` folder, or `COREPACK_ROOT` set), other scripts, version managers' shims and other
  major versions are passed over, and the `cmd-shim` script a global install leaves is followed to
  the binary its last line names (`# cmd-shim-target=<path>`). Otherwise Bruk downloads
  `@pnpm/exe.<platform>` of the newest pnpm 12 that's at least a day old, checked against the npm
  registry's integrity hash. pnpm 12 doesn't need Node.js.
- **Every pnpm** Bruk runs, its own or the user's, gets `PNPM_CONFIG_HOME` in the module's cache
  folder (so the user's global `config.yaml` and `auth.ini` aren't read), no `pnpm_config_*` or
  `npm_config_*` variables, and `--ignore-scripts`. The install folder's `pnpm-workspace.yaml`
  sets `pmOnFail: ignore`, Bruk's own `storeDir`, `minimumReleaseAge: 0` and the Node.js
  version as `nodeVersion` with `engineStrict: true`. `~/.npmrc` still applies, so private
  registries and proxies keep working. `ProcessSpec::with_env_keep` is what keeps
  `PNPM_CONFIG_HOME` while the `pnpm_config_` prefix goes.
- **Before the first install**, the `DownloadPreview` links the package's page on npmjs.com, and
  its size adds about 50 MB for Node.js and 25 MB for pnpm when Bruk would download its own.
- **Installing** puts the registry's package, at the registry's version, in
  `<data>/versions/<version>/` with its `package.json`, `pnpm-workspace.yaml` and pnpm's lockfile.
  Updates, pinning, rollback and pruning work as for binary agents.
- **Choosing a version**: `InstallVersion` installs any version of the registry's package on npm, not
  only the one the registry lists, and pins the agent to it, so a module using this installer can
  set `supports_version_choice`. It takes a whole version (`2.12.1`) and refuses a range or a tag.
  The registry gives arguments and environment only for the version it lists, so the others start
  with those too.
- **`engines`**: when a package doesn't accept the user's Node.js, the install is tried again with
  Bruk's copy, and that version runs on Bruk's copy until the next update. The settings page says
  why.
- **New releases** install as soon as the registry lists them, with whatever they depend on.
  `minimumReleaseAge: 0` turns off the day pnpm 12 waits by default.
- **Settings**: `settings_sections` shows the Node.js and pnpm in use (version and path), **Use
  mine** or **Use Bruk's copy** for each, **Re-detect**, and the installed adapter's and its
  components' versions (Codex's `@openai/codex`).

The module needs `Capability::process_with_login_shell_path()`, `Capability::Storage`, and
`Capability::network` with `REGISTRY_HOST`, `toolchain::NODE_DIST_HOST` (`nodejs.org`) and
`toolchain::NPM_REGISTRY_HOST` (`registry.npmjs.org`). pnpm downloads the packages itself, from
the registry `~/.npmrc` names.
