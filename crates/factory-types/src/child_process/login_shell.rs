//! The user's login-shell `PATH`, which an app started from Finder doesn't inherit: it gets
//! `/usr/bin:/bin:/usr/sbin:/sbin`, which misses Homebrew, nvm, fnm, Volta, asdf, mise and the
//! like.

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use super::{ChildCommand, lock};

/// How long [`login_shell_path`] gives the user's shell to start up and answer.
pub const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(10);

/// Set to `1` for the shell [`login_shell_path`] asks, so a user's startup files can skip slow
/// or interactive setup.
pub const RESOLVING_ENVIRONMENT_VAR: &str = "BRUK_RESOLVING_ENVIRONMENT";

/// Printed around the `PATH`, to find it among whatever the startup files print.
const MARKER: &str = "__BRUK_LOGIN_SHELL_PATH__";

static CACHED: Mutex<Option<Result<Vec<PathBuf>, LoginShellPathError>>> = Mutex::new(None);

/// Why the login shell's `PATH` couldn't be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginShellPathError {
    pub shell: PathBuf,
    pub reason: String,
}

impl fmt::Display for LoginShellPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "couldn't read PATH from the login shell `{}`: {}",
            self.shell.display(),
            self.reason
        )
    }
}

impl std::error::Error for LoginShellPathError {}

/// The `PATH` of the user's login shell, in order. The shell is asked once (`$SHELL -l -i -c`)
/// and the answer, or the failure, is kept for later calls; [`refresh_login_shell_path`] asks
/// again. Calls block while the shell is being asked, for up to [`LOGIN_SHELL_TIMEOUT`].
///
/// Outside Unix this is Bruk's own `PATH`.
pub fn login_shell_path() -> Result<Vec<PathBuf>, LoginShellPathError> {
    let mut cached = lock(&CACHED);
    if let Some(cached) = cached.as_ref() {
        return cached.clone();
    }
    let fresh = ask_login_shell();
    *cached = Some(fresh.clone());
    fresh
}

/// Asks the login shell again, as after the user installs a tool, and keeps the new answer for
/// [`login_shell_path`].
pub fn refresh_login_shell_path() -> Result<Vec<PathBuf>, LoginShellPathError> {
    let mut cached = lock(&CACHED);
    let fresh = ask_login_shell();
    *cached = Some(fresh.clone());
    fresh
}

#[cfg(unix)]
fn ask_login_shell() -> Result<Vec<PathBuf>, LoginShellPathError> {
    query_login_shell_path(&user_login_shell(), LOGIN_SHELL_TIMEOUT)
}

#[cfg(not(unix))]
fn ask_login_shell() -> Result<Vec<PathBuf>, LoginShellPathError> {
    Ok(std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default())
}

/// The user's login shell: `$SHELL`, or the shell in the user's account record when that isn't
/// set, or `/bin/sh`.
pub fn user_login_shell() -> PathBuf {
    if let Some(shell) = std::env::var_os("SHELL").map(PathBuf::from)
        && shell.is_absolute()
    {
        return shell;
    }
    account_shell().unwrap_or_else(|| PathBuf::from("/bin/sh"))
}

#[cfg(unix)]
fn account_shell() -> Option<PathBuf> {
    use std::{
        ffi::{CStr, OsStr},
        os::unix::ffi::OsStrExt,
    };

    let mut buf = vec![0 as libc::c_char; 1024];
    loop {
        // SAFETY: `passwd` is plain data, so all zeroes is a valid value.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `entry`, `buf` and `found` are valid for `getpwuid_r` to write to, and `buf`'s
        // length is passed with it. The strings it points `entry` at live in `buf`.
        let rc = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut entry,
                buf.as_mut_ptr(),
                buf.len(),
                &mut found,
            )
        };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || found.is_null() || entry.pw_shell.is_null() {
            return None;
        }
        // SAFETY: `pw_shell` points at a NUL-terminated string in `buf`, which is still alive.
        let shell = unsafe { CStr::from_ptr(entry.pw_shell) };
        let shell = PathBuf::from(OsStr::from_bytes(shell.to_bytes()));
        return shell.is_absolute().then_some(shell);
    }
}

#[cfg(not(unix))]
fn account_shell() -> Option<PathBuf> {
    None
}

/// Asks `shell` for its `PATH` as a login, interactive shell (`-l -i -c`), without caching.
///
/// The shell runs in a new session, so it can't take over the terminal Bruk was started from,
/// with stdin at `/dev/null`, in the home folder, and with [`RESOLVING_ENVIRONMENT_VAR`] set.
/// Whatever its startup files print is ignored. Empty entries are dropped.
pub fn query_login_shell_path(
    shell: &Path,
    timeout: Duration,
) -> Result<Vec<PathBuf>, LoginShellPathError> {
    let failed = |reason: String| LoginShellPathError {
        shell: shell.to_path_buf(),
        reason,
    };
    let script = format!("echo {MARKER}; printenv PATH; echo {MARKER}");
    let mut command = ChildCommand::new(shell)
        .args(["-l", "-i", "-c", script.as_str()])
        .env(RESOLVING_ENVIRONMENT_VAR, "1")
        .timeout(timeout)
        .drain_timeout(Duration::from_millis(500))
        .new_session();
    if let Some(home) = dirs::home_dir().filter(|home| home.is_dir()) {
        command = command.current_dir(home);
    }
    let output = command.run().map_err(|err| failed(err.to_string()))?;

    let stdout = output.stdout_text();
    match marked_path(&stdout) {
        Some(path) if !path.is_empty() => Ok(std::env::split_paths(path)
            .filter(|entry| !entry.as_os_str().is_empty())
            .collect()),
        Some(_) => Err(failed("PATH isn't set".to_owned())),
        None if output.success() => Err(failed("it didn't print PATH".to_owned())),
        None => {
            let stderr = output.stderr_text();
            let stderr = stderr.trim();
            let tail_start = stderr
                .char_indices()
                .rev()
                .nth(199)
                .map_or(0, |(index, _)| index);
            Err(failed(format!(
                "it exited with {}: {}",
                output.status,
                &stderr[tail_start..]
            )))
        }
    }
}

/// The text between the first two markers, trimmed.
fn marked_path(stdout: &str) -> Option<&str> {
    let (_, rest) = stdout.split_once(MARKER)?;
    let (path, _) = rest.split_once(MARKER)?;
    Some(path.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_is_found_among_startup_noise() {
        let stdout = format!(
            "Last login: Fri\r\n\x1b]1337;junk\x07{MARKER}\r\n/a/bin:/usr/bin\r\n{MARKER}\nbye\n"
        );
        assert_eq!(marked_path(&stdout), Some("/a/bin:/usr/bin"));
    }

    #[test]
    fn no_markers_means_no_path() {
        assert_eq!(marked_path("PATH=/usr/bin"), None);
        assert_eq!(marked_path(&format!("{MARKER}\n/usr/bin")), None);
    }
}
