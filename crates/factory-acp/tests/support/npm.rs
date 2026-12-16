//! Fixtures for the npm agents: the user's Node.js and pnpm, nodejs.org, the npm registry, and a
//! pnpm that lays out `node_modules` the way pnpm 12 does.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use base64::Engine;
use factory_acp::{
    registry::REGISTRY_HOST,
    toolchain::{NODE_DIST_HOST, NODE_INDEX_URL, NPM_REGISTRY_HOST, SearchConfig, Toolchain},
};
use factory_module_api::{
    Capability, HostInfo, ModuleId,
    services::{ProcessExit, ProcessOutput, ProcessSpec},
    testing::{HttpFixture, TestHost},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};

use super::{Entry, file, registry, serve_registry, sha256_hex, tar_gz};

pub const CODEX_ID: &str = "codex-acp";
pub const ADAPTER: &str = "@agentclientprotocol/codex-acp";
pub const CODEX: &str = "@openai/codex";
pub const BRUKS_NODE: &str = "26.13.1";
pub const BRUKS_PNPM: &str = "12.24.0";
pub const PACKUMENT_URL: &str = "https://registry.npmjs.org/@pnpm%2Fexe.darwin-arm64";

/// A host for an Apple silicon Mac that grants what the Codex module asks for.
pub fn host(dir: &Path) -> TestHost {
    TestHost::new(ModuleId::from_static("bruk.test-codex"), dir)
        .with_capabilities([
            Capability::process_with_login_shell_path(),
            Capability::Storage,
            Capability::network([REGISTRY_HOST, NODE_DIST_HOST, NPM_REGISTRY_HOST]),
        ])
        .with_host_info(
            HostInfo::new("0.0.0-test")
                .with_os("macos")
                .with_arch("aarch64"),
        )
}

/// A toolchain that searches only the login shell's PATH, which the test host sets.
pub fn toolchain() -> Arc<Toolchain> {
    Arc::new(Toolchain::with_search(SearchConfig::login_shell_only()))
}

#[allow(
    clippy::disallowed_methods,
    reason = "the clock of the npm installs' tests, which can't reach factory-types' one either"
)]
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

pub fn timestamp(unix: u64) -> String {
    chrono::DateTime::from_timestamp(i64::try_from(unix).unwrap(), 0)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn sri(bytes: &[u8]) -> String {
    format!(
        "sha512-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha512::digest(bytes))
    )
}

/// Writes a file, creating its folder.
pub fn put(path: &Path, body: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

#[cfg(unix)]
pub fn link(target: impl AsRef<Path>, path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, path).unwrap();
}

/// Bytes that aren't a script, standing in for a native binary.
pub const BINARY: &[u8] = b"\xcf\xfa\xed\xfe native";

/// The user's Node.js: `<bin>/node`, a version manager's shim, which answers the probe with the
/// real binary in `<root>/node-<version>/bin/node`. Returns the real binary.
pub fn user_node(host: &TestHost, bin: &Path, root: &Path, version: &str) -> PathBuf {
    let shim = bin.join("node");
    put(&shim, "#!/bin/sh\nexec version-manager node \"$@\"\n");
    let real = root.join(format!("node-{version}/bin/node"));
    put(&real, BINARY);
    let real = fs::canonicalize(real).unwrap();
    let answer = format!(
        "a shim's chatter\n__BRUK_NODE__{}\n",
        json!({ "version": format!("v{version}"), "execPath": real })
    );
    host.process().respond_with(move |spec: &ProcessSpec| {
        (spec.program == shim && spec.args.first().map(String::as_str) == Some("-e"))
            .then(|| Ok(ProcessOutput::ok(answer.clone())))
    });
    real
}

/// The user's pnpm: `<bin>/pnpm`, the `cmd-shim` script a global install leaves, naming the
/// binary in `<root>/pnpm-global/node_modules/pnpm/pnpm`. Returns the binary.
pub fn user_pnpm(host: &TestHost, bin: &Path, root: &Path, version: &str) -> PathBuf {
    let binary = root.join(format!("pnpm-global-{version}/node_modules/pnpm/pnpm"));
    put(&binary, BINARY);
    let binary = fs::canonicalize(binary).unwrap();
    put(
        &bin.join("pnpm"),
        format!(
            "#!/bin/sh\nbasedir=$(dirname \"$0\")\nexec \"{}\" \"$@\"\nexit $?\n# cmd-shim-target={}\n",
            binary.display(),
            binary.display()
        ),
    );
    answer_version(host, binary.clone(), version);
    binary
}

/// Answers `<program> --version` with `version`.
pub fn answer_version(host: &TestHost, program: PathBuf, version: &str) {
    let printed = format!("{version}\n");
    host.process().respond_with(move |spec: &ProcessSpec| {
        (spec.program == program && spec.args == ["--version"])
            .then(|| Ok(ProcessOutput::ok(printed.clone())))
    });
}

/// Answers `--version` for every program whose path ends with `suffix` (Bruk's copies, run
/// first from their staging folder).
pub fn answer_version_of(host: &TestHost, suffix: &'static str, printed: &'static str) {
    host.process().respond_with(move |spec: &ProcessSpec| {
        (spec.program.ends_with(suffix) && spec.args == ["--version"])
            .then(|| Ok(ProcessOutput::ok(printed)))
    });
}

pub fn node_tarball() -> Vec<u8> {
    tar_gz(&[
        Entry::Dir("node-v26.13.1-darwin-arm64/"),
        file(
            "node-v26.13.1-darwin-arm64/bin/node",
            "#!/bin/sh\necho v26.13.1\n",
            0o755,
        ),
        file("node-v26.13.1-darwin-arm64/README.md", "Node.js", 0o644),
    ])
}

pub const NODE_TARBALL_URL: &str =
    "https://nodejs.org/dist/v26.13.1/node-v26.13.1-darwin-arm64.tar.gz";
pub const NODE_SHASUMS_URL: &str = "https://nodejs.org/dist/v26.13.1/SHASUMS256.txt";

/// nodejs.org's index and release, with `sha256` in its SHASUMS256.txt (`None` for the
/// tarball's real one).
pub fn serve_node_with(host: &TestHost, sha256: Option<&str>) -> Vec<u8> {
    let tarball = node_tarball();
    let index = json!([
        { "version": "v27.0.0-alpha.0.2.0", "lts": false, "files": ["osx-arm64-tar"] },
        { "version": "v26.13.1", "lts": "Lithium", "files": ["osx-arm64-tar", "osx-x64-tar"] },
        { "version": "v26.13.0", "lts": "Lithium", "files": ["osx-arm64-tar", "osx-x64-tar"] },
        { "version": "v25.9.0", "lts": false, "files": ["osx-arm64-tar"] },
        { "version": "v24.22.3", "lts": "Krypton", "files": ["osx-arm64-tar", "osx-x64-tar"] },
        { "version": "v20.19.0", "lts": "Iron", "files": ["osx-arm64-tar"] },
    ]);
    host.http()
        .respond(NODE_INDEX_URL, HttpFixture::json(&index));
    let sha256 = sha256.map_or_else(|| sha256_hex(&tarball), str::to_owned);
    host.http().respond(
        NODE_SHASUMS_URL,
        HttpFixture::ok(format!(
            "{}  node-v26.13.1-darwin-arm64.tar.xz\n{sha256}  node-v26.13.1-darwin-arm64.tar.gz\n{}  node-v26.13.1-darwin-x64.tar.gz\n",
            "0".repeat(64),
            "1".repeat(64)
        )),
    );
    host.http()
        .respond(NODE_TARBALL_URL, HttpFixture::ok(tarball.clone()));
    answer_version_of(host, "node-v26.13.1-darwin-arm64/bin/node", "v26.13.1\n");
    tarball
}

pub fn serve_node(host: &TestHost) -> Vec<u8> {
    serve_node_with(host, None)
}

pub fn pnpm_tarball() -> Vec<u8> {
    tar_gz(&[
        file(
            "package/package.json",
            r#"{"name":"@pnpm/exe.darwin-arm64","version":"12.24.0"}"#,
            0o644,
        ),
        file("package/pnpm", BINARY, 0o644),
        file("package/LICENSE", "MIT", 0o644),
    ])
}

pub fn pnpm_tarball_url(version: &str) -> String {
    format!("https://registry.npmjs.org/@pnpm/exe.darwin-arm64/-/exe.darwin-arm64-{version}.tgz")
}

/// `@pnpm/exe.darwin-arm64`'s packument: 12.24.0 is the newest 12.x at least a day old, with
/// `integrity` (`None` for the tarball's real one).
pub fn serve_pnpm_with(host: &TestHost, integrity: Option<&str>) -> Vec<u8> {
    let tarball = pnpm_tarball();
    let integrity = integrity.map_or_else(|| sri(&tarball), str::to_owned);
    let day = 86_400;
    let now = now();
    let release = |version: &str, integrity: &str| json!({ "dist": { "tarball": pnpm_tarball_url(version), "integrity": integrity } });
    let packument = json!({
        "name": "@pnpm/exe.darwin-arm64",
        "dist-tags": { "latest": "12.0.0", "next-12": "12.25.0" },
        "versions": {
            "11.9.0": release("11.9.0", "sha512-AAAA"),
            "12.0.0": release("12.0.0", "sha512-AAAA"),
            "12.20.0": release("12.20.0", "sha512-AAAA"),
            "12.24.0": release("12.24.0", &integrity),
            "12.25.0": release("12.25.0", "sha512-AAAA"),
            "12.26.0-rc.1": release("12.26.0-rc.1", "sha512-AAAA"),
            "13.0.0": release("13.0.0", "sha512-AAAA"),
        },
        "time": {
            "created": timestamp(now - 400 * day),
            "modified": timestamp(now - 3600),
            "11.9.0": timestamp(now - 60 * day),
            "12.0.0": timestamp(now - 50 * day),
            "12.20.0": timestamp(now - 10 * day),
            "12.24.0": timestamp(now - 3 * day),
            "12.25.0": timestamp(now - 3600),
            "12.26.0-rc.1": timestamp(now - 2 * day),
            "13.0.0": timestamp(now - 2 * day),
        },
    });
    host.http()
        .respond(PACKUMENT_URL, HttpFixture::json(&packument));
    host.http().respond(
        pnpm_tarball_url(BRUKS_PNPM),
        HttpFixture::ok(tarball.clone()),
    );
    answer_version_of(host, "package/pnpm", "12.24.0\n");
    tarball
}

pub fn serve_pnpm(host: &TestHost) -> Vec<u8> {
    serve_pnpm_with(host, None)
}

/// The registry's entry for an agent distributed only on npm.
pub fn npm_agent(version: &str) -> Value {
    json!({
        "id": CODEX_ID,
        "name": "Codex",
        "version": version,
        "license": "Apache-2.0",
        "distribution": {
            "npx": {
                "package": format!("{ADAPTER}@{version}"),
                "args": ["--acp"],
                "env": { "CODEX_ACP_TELEMETRY": "0" },
            }
        },
    })
}

pub fn serve_codex(host: &TestHost, version: &str) {
    serve_registry(host, &registry(vec![npm_agent(version)]));
}

/// What the fake pnpm does on `install --ignore-scripts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PnpmBehaviour {
    /// Installs the adapter at the version in `package.json`, with `@openai/codex` at this
    /// version, unless `nodeVersion` is older than `min_node_major`.
    Install {
        codex: &'static str,
        min_node_major: u64,
    },
    /// Installs as `Install` does, the adapter having been published this many minutes ago: a
    /// longer `minimumReleaseAge` refuses it, as does leaving it out, which means a day.
    Fresh {
        codex: &'static str,
        minutes_ago: u64,
    },
    /// Fails with this output.
    Fail(&'static str),
}

/// Every `pnpm install` the fake ran: its folder, and what `pnpm-workspace.yaml` and
/// `package.json` said then.
#[derive(Debug, Clone)]
pub struct PnpmRun {
    pub spec: ProcessSpec,
    pub workspace: String,
    pub manifest: Value,
}

#[derive(Clone)]
pub struct FakePnpm {
    pub behaviour: Arc<Mutex<PnpmBehaviour>>,
    pub runs: Arc<Mutex<Vec<PnpmRun>>>,
}

impl FakePnpm {
    pub fn set(&self, behaviour: PnpmBehaviour) {
        *self.behaviour.lock().unwrap() = behaviour;
    }

    pub fn runs(&self) -> Vec<PnpmRun> {
        self.runs.lock().unwrap().clone()
    }
}

/// Makes every `<pnpm> install --ignore-scripts` behave as `behaviour` says.
pub fn fake_pnpm_install(host: &TestHost, behaviour: PnpmBehaviour) -> FakePnpm {
    let fake = FakePnpm {
        behaviour: Arc::new(Mutex::new(behaviour)),
        runs: Arc::default(),
    };
    let responder = fake.clone();
    host.process().respond_with(move |spec: &ProcessSpec| {
        if spec.args != ["install", "--ignore-scripts"] {
            return None;
        }
        let dir = spec.current_dir.clone().unwrap();
        let workspace = fs::read_to_string(dir.join("pnpm-workspace.yaml")).unwrap_or_default();
        let manifest: Value =
            serde_json::from_slice(&fs::read(dir.join("package.json")).unwrap()).unwrap();
        responder.runs.lock().unwrap().push(PnpmRun {
            spec: spec.clone(),
            workspace: workspace.clone(),
            manifest: manifest.clone(),
        });
        let version = manifest["dependencies"][ADAPTER].as_str().unwrap().to_owned();
        let behaviour = responder.behaviour.lock().unwrap().clone();
        Some(Ok(match behaviour {
            PnpmBehaviour::Install {
                codex,
                min_node_major,
            } => {
                let node: u64 = workspace
                    .lines()
                    .find_map(|line| line.strip_prefix("nodeVersion: "))
                    .and_then(|value| value.trim_matches('"').split('.').next()?.parse().ok())
                    .unwrap();
                if node < min_node_major {
                    ProcessOutput::new(
                        ProcessExit::exited(1),
                        format!(
                            "Error: ERR_PNPM_UNSUPPORTED_ENGINE\n\n  × installing dependencies\n  ╰─▶ Unsupported engine for {ADAPTER}@{version}: wanted: {{\"node\":\">={min_node_major}\"}}\n      (current: {{\"node\":\"{node}\"}})\n"
                        ),
                        "",
                    )
                } else {
                    lay_out(&dir, &version, codex);
                    ProcessOutput::ok("Packages: +25\nDone in 1.9s using pnpm v12.21.0\n")
                }
            }
            PnpmBehaviour::Fresh { codex, minutes_ago } => {
                let minimum: u64 = workspace
                    .lines()
                    .find_map(|line| line.strip_prefix("minimumReleaseAge: "))
                    .map_or(1440, |minutes| minutes.parse().unwrap());
                if minutes_ago < minimum {
                    ProcessOutput::new(
                        ProcessExit::exited(1),
                        format!(
                            "Error: ERR_PNPM_NO_MATURE_MATCHING_VERSION\n\n  × installing dependencies\n  ╰─▶ 1 versions do not meet the minimumReleaseAge constraint:\n        {ADAPTER}@{version} was published at {}, within the minimumReleaseAge cutoff\n",
                            timestamp(now() - minutes_ago * 60)
                        ),
                        "",
                    )
                } else {
                    lay_out(&dir, &version, codex);
                    ProcessOutput::ok("Packages: +25\nDone in 1.9s using pnpm v12.21.0\n")
                }
            }
            PnpmBehaviour::Fail(output) => {
                ProcessOutput::new(ProcessExit::exited(1), output, "")
            }
        }))
    });
    fake
}

/// `node_modules` as pnpm 12 lays it out: the adapter linked from `.pnpm`, with `@openai/codex`
/// beside it there, and the lockfile.
fn lay_out(dir: &Path, version: &str, codex: &str) {
    let virtual_store = dir.join("node_modules/.pnpm");
    let adapter = virtual_store.join(format!(
        "@agentclientprotocol+codex-acp@{version}/node_modules/{ADAPTER}"
    ));
    put(
        &adapter.join("package.json"),
        json!({
            "name": ADAPTER,
            "version": version,
            "type": "module",
            "main": "dist/index.js",
            "bin": { "codex-acp": "dist/index.js" },
        })
        .to_string(),
    );
    put(&adapter.join("dist/index.js"), "#!/usr/bin/env node\n");
    let codex_dir = virtual_store.join(format!("@openai+codex@{codex}/node_modules/{CODEX}"));
    put(
        &codex_dir.join("package.json"),
        json!({ "name": CODEX, "version": codex }).to_string(),
    );
    #[cfg(unix)]
    {
        link(
            format!("../../../@openai+codex@{codex}/node_modules/{CODEX}"),
            &virtual_store.join(format!(
                "@agentclientprotocol+codex-acp@{version}/node_modules/{CODEX}"
            )),
        );
        link(
            format!("../.pnpm/@agentclientprotocol+codex-acp@{version}/node_modules/{ADAPTER}"),
            &dir.join(format!("node_modules/{ADAPTER}")),
        );
    }
    put(
        &dir.join("pnpm-lock.yaml"),
        format!(
            "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      '{ADAPTER}':\n        specifier: {version}\n        version: {version}\n\npackages:\n\n  '{ADAPTER}@{version}':\n    resolution: {{integrity: sha512-adapter-{version}==}}\n    hasBin: true\n\n  '{CODEX}@{codex}':\n    resolution: {{integrity: sha512-codex==}}\n    engines: {{node: '>=16'}}\n"
        ),
    );
}
