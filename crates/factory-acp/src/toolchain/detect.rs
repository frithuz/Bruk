//! Finding the user's own Node.js and pnpm: on the login shell's `PATH` and in the folders
//! installers and version managers use.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

use factory_module_api::{CancelToken, ModuleContext, services::ProcessSpec};
use serde::{Deserialize, Serialize};

use super::{NODE_MIN_MAJOR, PNPM_MAJOR, Tool, pnpm, version::Version};

/// How long a probe (`node -e`, `pnpm --version`) may take. A version manager's shim can be
/// slow the first time.
pub(super) const PROBE_TIMEOUT_SECS: u64 = 20;

/// Prints the Node.js version and the real binary behind whatever ran it, after this marker,
/// so a shim's own chatter on stdout doesn't get in the way.
const NODE_MARKER: &str = "__BRUK_NODE__";
const NODE_PROBE: &str = "process.stdout.write('\\n__BRUK_NODE__' + JSON.stringify({ version: process.version, execPath: process.execPath }) + '\\n')";

/// The folders a Mac that started Bruk from Finder still has on its `PATH`, searched last.
const SYSTEM_PATH: &[&str] = &["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Where to look for the user's Node.js and pnpm besides the login shell's `PATH`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SearchConfig {
    /// The user's home folder, for the version managers' folders under it.
    pub home: Option<PathBuf>,
    /// The folders searched after the login shell's `PATH`. `None` for
    /// [`SearchConfig::usual_dirs`].
    pub dirs: Option<Vec<PathBuf>>,
    /// `COREPACK_ROOT` is set, so a `pnpm` found is Corepack's.
    pub corepack_root: bool,
}

impl SearchConfig {
    /// The usual folders under Bruk's `HOME`, and whether `COREPACK_ROOT` is set in Bruk's
    /// environment.
    pub fn from_environment() -> Self {
        let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        Self {
            home: set("HOME").map(PathBuf::from),
            dirs: None,
            corepack_root: set("COREPACK_ROOT").is_some(),
        }
    }

    /// Nothing but the login shell's `PATH`: no home folder, no other folders. Add some with
    /// [`SearchConfig::with_dirs`].
    pub fn login_shell_only() -> Self {
        Self {
            home: None,
            dirs: Some(Vec::new()),
            corepack_root: false,
        }
    }

    #[must_use]
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    /// Searches these folders after the login shell's `PATH`, instead of the usual ones.
    #[must_use]
    pub fn with_dirs<I, P>(mut self, dirs: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.dirs = Some(dirs.into_iter().map(Into::into).collect());
        self
    }

    #[must_use]
    pub fn with_corepack_root(mut self, set: bool) -> Self {
        self.corepack_root = set;
        self
    }

    /// The folders searched after the login shell's `PATH`.
    pub fn search_dirs(&self) -> Vec<PathBuf> {
        self.dirs
            .clone()
            .unwrap_or_else(|| Self::usual_dirs(self.home.as_deref()))
    }

    /// Where Homebrew, MacPorts, pnpm, Volta, nvm, fnm, mise, asdf and nodenv put Node.js and
    /// pnpm, newest versions first where a folder holds several.
    pub fn usual_dirs(home: Option<&Path>) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = vec!["/opt/homebrew/bin".into(), "/usr/local/bin".into()];
        // Homebrew's versioned formulae (`node@22`) aren't linked onto the PATH.
        for opt in ["/opt/homebrew/opt", "/usr/local/opt"] {
            dirs.extend(versioned_children(
                Path::new(opt),
                "node@",
                Path::new("bin"),
            ));
        }
        dirs.push("/opt/local/bin".into());
        if let Some(home) = home {
            dirs.push(home.join("Library/pnpm/bin"));
            dirs.push(home.join("Library/pnpm"));
            dirs.push(home.join(".local/share/pnpm"));
            dirs.push(home.join(".volta/bin"));
            dirs.extend(versioned_children(
                &home.join(".nvm/versions/node"),
                "v",
                Path::new("bin"),
            ));
            dirs.push(home.join("Library/Application Support/fnm/aliases/default/bin"));
            dirs.push(home.join(".local/share/fnm/aliases/default/bin"));
            dirs.push(home.join(".fnm/aliases/default/bin"));
            dirs.push(home.join(".local/share/mise/shims"));
            dirs.push(home.join(".asdf/shims"));
            dirs.push(home.join(".nodenv/shims"));
            dirs.push(home.join(".local/bin"));
        }
        dirs
    }
}

/// `<parent>/<prefix><version>/<suffix>` for each child named that way, newest version first.
fn versioned_children(parent: &Path, prefix: &str, suffix: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut found: Vec<((u64, u64, u64), PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let rest = name.strip_prefix(prefix)?;
            let mut numbers = rest
                .split(|c: char| !c.is_ascii_digit())
                .filter(|part| !part.is_empty())
                .map(|part| part.parse::<u64>().unwrap_or(0));
            let key = (
                numbers.next()?,
                numbers.next().unwrap_or(0),
                numbers.next().unwrap_or(0),
            );
            Some((key, entry.path().join(suffix)))
        })
        .collect();
    found.sort_by_key(|(key, _)| std::cmp::Reverse(*key));
    found.into_iter().map(|(_, path)| path).collect()
}

/// A Node.js or pnpm of the user's that Bruk can run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FoundTool {
    pub tool: Tool,
    pub version: String,
    /// The real binary, which Bruk runs directly, so a version manager's shim can't switch
    /// versions under it.
    pub program: PathBuf,
    /// Where it was found (`/opt/homebrew/bin/node`, a shim, a pnpm `cmd-shim` script).
    pub found_at: PathBuf,
    /// For Node.js, what `found_at` resolved to when it was found: when it resolves elsewhere
    /// now (Homebrew relinked it), Bruk looks again. A version manager's shim resolves to itself
    /// however it switches, so it isn't asked again on every launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found_at_target: Option<PathBuf>,
}

impl FoundTool {
    /// Whether `found_at` now resolves to something other than when it was found.
    pub(crate) fn relinked(&self) -> bool {
        self.found_at_target
            .as_ref()
            .is_some_and(|target| fs::canonicalize(&self.found_at).ok().as_ref() != Some(target))
    }
}

/// A Node.js or pnpm of the user's that Bruk can't use, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PassedOver {
    pub tool: Tool,
    pub path: PathBuf,
    #[serde(default)]
    pub version: Option<String>,
    /// Reads after the path (`"is older than Node.js 22"`).
    pub reason: String,
}

impl PassedOver {
    fn new(tool: Tool, path: &Path, version: Option<String>, reason: impl Into<String>) -> Self {
        Self {
            tool,
            path: path.to_owned(),
            version,
            reason: reason.into(),
        }
    }

    /// `"Node.js 20.11.0 at /opt/homebrew/bin/node is older than Node.js 22"`.
    pub fn describe(&self) -> String {
        let name = self.tool.name();
        match &self.version {
            Some(version) => format!(
                "{name} {version} at {} {}",
                self.path.display(),
                self.reason
            ),
            None => format!("{name} at {} {}", self.path.display(), self.reason),
        }
    }
}

/// What Bruk found of the user's own Node.js and pnpm.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Detection {
    /// The first Node.js 22 or later, in search order.
    #[serde(default)]
    pub node: Option<FoundTool>,
    /// The first pnpm 12, in search order.
    #[serde(default)]
    pub pnpm: Option<FoundTool>,
    /// What was found and couldn't be used, in search order.
    #[serde(default)]
    pub passed_over: Vec<PassedOver>,
}

impl Detection {
    /// The user's copy of `tool`, if one is suitable.
    pub fn found(&self, tool: Tool) -> Option<&FoundTool> {
        match tool {
            Tool::Node => self.node.as_ref(),
            Tool::Pnpm => self.pnpm.as_ref(),
        }
    }

    /// The copies of `tool` that couldn't be used.
    pub fn passed_over(&self, tool: Tool) -> impl Iterator<Item = &PassedOver> {
        self.passed_over
            .iter()
            .filter(move |passed| passed.tool == tool)
    }
}

/// Searches the login shell's `PATH`, then `config`'s folders.
pub(super) fn detect(
    ctx: &ModuleContext,
    config: &SearchConfig,
    cancel: &CancelToken,
) -> Detection {
    let login_path = ctx.process().login_shell_path().unwrap_or_else(|err| {
        ctx.log().warn(
            super::LOG_TARGET,
            &format!("couldn't read the login shell's PATH, so only the usual folders are searched: {err}"),
        );
        Vec::new()
    });
    let mut seen = BTreeSet::new();
    let dirs: Vec<PathBuf> = login_path
        .into_iter()
        .chain(config.search_dirs())
        .filter(|dir| dir.is_absolute() && seen.insert(dir.clone()))
        .collect();
    // Shims run with the user's PATH, so they find their own version manager.
    let path = std::env::join_paths(
        dirs.iter()
            .cloned()
            .chain(SYSTEM_PATH.iter().map(PathBuf::from)),
    )
    .map(|joined| joined.to_string_lossy().into_owned())
    .unwrap_or_default();
    // A shim picks its version from the folder it runs in: Bruk's, not a repository's with a
    // .nvmrc or .node-version.
    let cwd = ctx.storage().cache_dir().ok();

    let mut detection = Detection::default();
    find_node(ctx, &dirs, &path, cwd.as_deref(), cancel, &mut detection);
    find_pnpm(ctx, config, &dirs, cwd.as_deref(), cancel, &mut detection);
    for passed in &detection.passed_over {
        ctx.log().info(
            super::LOG_TARGET,
            &format!("not using {}", passed.describe()),
        );
    }
    for found in [&detection.node, &detection.pnpm].into_iter().flatten() {
        ctx.log().info(
            super::LOG_TARGET,
            &format!(
                "found {} {} at {}",
                found.tool.name(),
                found.version,
                found.program.display()
            ),
        );
    }
    detection
}

fn candidates<'a>(dirs: &'a [PathBuf], name: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    let mut seen = BTreeSet::new();
    dirs.iter()
        .map(move |dir| dir.join(name))
        .filter(|candidate| candidate.is_file())
        .filter(move |candidate| {
            seen.insert(fs::canonicalize(candidate).unwrap_or_else(|_| candidate.clone()))
        })
}

fn find_node(
    ctx: &ModuleContext,
    dirs: &[PathBuf],
    path: &str,
    cwd: Option<&Path>,
    cancel: &CancelToken,
    detection: &mut Detection,
) {
    let mut seen = BTreeSet::new();
    for candidate in candidates(dirs, "node") {
        if cancel.is_cancelled() {
            return;
        }
        let (version, program) = match probe_node(ctx, &candidate, path, cwd, cancel) {
            Ok(found) => found,
            Err(reason) => {
                detection
                    .passed_over
                    .push(PassedOver::new(Tool::Node, &candidate, None, reason));
                continue;
            }
        };
        if !seen.insert(program.clone()) {
            continue;
        }
        if version.major < NODE_MIN_MAJOR || !version.is_release() {
            let reason = if version.is_release() {
                format!("is older than Node.js {NODE_MIN_MAJOR}")
            } else {
                "is a pre-release".to_owned()
            };
            detection.passed_over.push(PassedOver::new(
                Tool::Node,
                &candidate,
                Some(version.to_string()),
                reason,
            ));
            continue;
        }
        if detection.node.is_none() {
            detection.node = Some(FoundTool {
                tool: Tool::Node,
                version: version.to_string(),
                program,
                found_at_target: fs::canonicalize(&candidate).ok(),
                found_at: candidate,
            });
        }
    }
}

/// Runs a candidate from Bruk's folder and asks it for its version and the real binary.
fn probe_node(
    ctx: &ModuleContext,
    candidate: &Path,
    path: &str,
    cwd: Option<&Path>,
    cancel: &CancelToken,
) -> Result<(Version, PathBuf), String> {
    let mut spec = ProcessSpec::new(candidate)
        .with_args(["-e", NODE_PROBE])
        .with_env("PATH", path)
        .with_env_remove("NODE_OPTIONS")
        .with_timeout_secs(PROBE_TIMEOUT_SECS);
    if let Some(cwd) = cwd {
        spec = spec.with_current_dir(cwd);
    }
    let output = ctx
        .process()
        .run(spec, cancel)
        .map_err(|err| format!("couldn't be run: {err}"))?;
    if !output.success() {
        return Err(failed(&output.stderr));
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Probe {
        version: String,
        exec_path: PathBuf,
    }
    let probe: Probe = output
        .stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(NODE_MARKER))
        .and_then(|json| serde_json::from_str(json).ok())
        .ok_or_else(|| "didn't say which Node.js it is".to_owned())?;
    let version = Version::parse(&probe.version)
        .ok_or_else(|| format!("gave a version Bruk can't read ({})", probe.version))?;
    let program = fs::canonicalize(&probe.exec_path)
        .ok()
        .filter(|program| program.is_file())
        .ok_or_else(|| {
            format!(
                "runs from {}, which Bruk can't find",
                probe.exec_path.display()
            )
        })?;
    Ok((version, program))
}

fn find_pnpm(
    ctx: &ModuleContext,
    config: &SearchConfig,
    dirs: &[PathBuf],
    cwd: Option<&Path>,
    cancel: &CancelToken,
    detection: &mut Detection,
) {
    let mut seen = BTreeSet::new();
    for candidate in candidates(dirs, "pnpm") {
        if cancel.is_cancelled() {
            return;
        }
        let program = match resolve_pnpm(&candidate, config.corepack_root) {
            Ok(program) => program,
            Err(reason) => {
                detection
                    .passed_over
                    .push(PassedOver::new(Tool::Pnpm, &candidate, None, reason));
                continue;
            }
        };
        if !seen.insert(program.clone()) {
            continue;
        }
        let version = match probe_pnpm(ctx, &program, cwd, cancel) {
            Ok(version) => version,
            Err(reason) => {
                detection
                    .passed_over
                    .push(PassedOver::new(Tool::Pnpm, &candidate, None, reason));
                continue;
            }
        };
        if version.major != PNPM_MAJOR || !version.is_release() {
            detection.passed_over.push(PassedOver::new(
                Tool::Pnpm,
                &candidate,
                Some(version.to_string()),
                format!("isn't pnpm {PNPM_MAJOR}"),
            ));
            continue;
        }
        if detection.pnpm.is_none() {
            detection.pnpm = Some(FoundTool {
                tool: Tool::Pnpm,
                version: version.to_string(),
                program,
                found_at: candidate,
                found_at_target: None,
            });
        }
    }
}

/// The native binary behind a `pnpm` found on the PATH: through links, and through the
/// `cmd-shim` script a global install can leave instead of a link.
fn resolve_pnpm(candidate: &Path, corepack_root: bool) -> Result<PathBuf, String> {
    let corepack = || "is Corepack's, and Bruk doesn't use Corepack".to_owned();
    if corepack_root {
        return Err(corepack());
    }
    let mut program =
        fs::canonicalize(candidate).map_err(|err| format!("can't be resolved: {err}"))?;
    if is_corepack(&program) {
        return Err(corepack());
    }
    if is_script(&program) {
        let target = cmd_shim_target(&program)
            .ok_or_else(|| "is a script, not pnpm's own binary".to_owned())?;
        program = fs::canonicalize(&target)
            .map_err(|_| format!("points at {}, which isn't there", target.display()))?;
        if is_corepack(&program) {
            return Err(corepack());
        }
        if is_script(&program) {
            return Err(format!(
                "points at {}, a script rather than pnpm's own binary",
                program.display()
            ));
        }
    }
    // A version manager's shim (Volta's, mise's) is a binary of its own that picks a version
    // when it runs; pnpm's own binary is called pnpm.
    if program.file_name().and_then(|name| name.to_str()) != Some("pnpm") {
        return Err(format!("runs {}, not pnpm's own binary", program.display()));
    }
    Ok(program)
}

fn is_corepack(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str().eq_ignore_ascii_case("corepack"))
}

fn is_script(path: &Path) -> bool {
    let mut magic = [0; 2];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok_and(|()| magic == *b"#!")
}

/// The binary a `cmd-shim` script runs, from its last line: `# cmd-shim-target=<path>`.
fn cmd_shim_target(script: &Path) -> Option<PathBuf> {
    let mut text = String::new();
    File::open(script)
        .ok()?
        .take(1 << 20)
        .read_to_string(&mut text)
        .ok()?;
    let target = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())?
        .trim()
        .strip_prefix("# cmd-shim-target=")?
        .trim();
    if target.is_empty() {
        return None;
    }
    let target = PathBuf::from(target);
    Some(if target.is_absolute() {
        target
    } else {
        script.parent()?.join(target)
    })
}

fn probe_pnpm(
    ctx: &ModuleContext,
    program: &Path,
    cwd: Option<&Path>,
    cancel: &CancelToken,
) -> Result<Version, String> {
    let dir = match cwd {
        Some(cwd) => cwd.to_owned(),
        None => return Err("can't be run without Bruk's cache folder".to_owned()),
    };
    let spec = pnpm::pnpm_command(ctx, program, &dir)
        .map_err(|err| format!("couldn't be run: {err}"))?
        .with_arg("--version")
        .with_timeout_secs(PROBE_TIMEOUT_SECS);
    let output = ctx
        .process()
        .run(spec, cancel)
        .map_err(|err| format!("couldn't be run: {err}"))?;
    if !output.success() {
        return Err(failed(&output.stderr));
    }
    let printed = output
        .stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty());
    printed
        .and_then(Version::parse)
        .ok_or_else(|| "didn't say which version it is".to_owned())
}

fn failed(stderr: &str) -> String {
    match stderr.lines().rev().find(|line| !line.trim().is_empty()) {
        Some(line) => format!("failed when asked for its version: {}", line.trim()),
        None => "failed when asked for its version".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmd_shim_scripts_name_their_binary_on_the_last_line() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("pnpm");
        fs::write(
            &script,
            "#!/bin/sh\nexec \"$basedir/x\" \"$@\"\nexit $?\n# cmd-shim-target=/opt/pnpm/global/node_modules/pnpm/pnpm\n\n",
        )
        .unwrap();
        assert_eq!(
            cmd_shim_target(&script),
            Some(PathBuf::from("/opt/pnpm/global/node_modules/pnpm/pnpm"))
        );
        fs::write(&script, "#!/bin/sh\n# cmd-shim-target=../lib/pnpm\n").unwrap();
        assert_eq!(
            cmd_shim_target(&script),
            Some(dir.path().join("../lib/pnpm"))
        );
        fs::write(&script, "#!/bin/sh\n# cmd-shim-target=/x\nexit 0\n").unwrap();
        assert_eq!(cmd_shim_target(&script), None);
    }

    #[test]
    fn versioned_folders_come_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["v20.11.0", "v22.9.0", "v22.11.0", "system", "v8.0.0"] {
            fs::create_dir(dir.path().join(name)).unwrap();
        }
        let found = versioned_children(dir.path(), "v", Path::new("bin"));
        assert_eq!(
            found,
            ["v22.11.0", "v22.9.0", "v20.11.0", "v8.0.0"]
                .map(|name| dir.path().join(name).join("bin"))
        );
    }

    #[test]
    fn the_usual_folders_include_the_version_managers() {
        let dirs = SearchConfig::usual_dirs(Some(Path::new("/Users/dev")));
        for expected in [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/Users/dev/.volta/bin",
            "/Users/dev/.local/share/mise/shims",
            "/Users/dev/.asdf/shims",
            "/Users/dev/Library/pnpm/bin",
            "/Users/dev/Library/Application Support/fnm/aliases/default/bin",
        ] {
            assert!(dirs.contains(&PathBuf::from(expected)), "{expected}");
        }
        assert_eq!(
            SearchConfig::login_shell_only().search_dirs(),
            Vec::<PathBuf>::new()
        );
    }
}
