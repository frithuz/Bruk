//! The `PATH` Bruk gives the commands it runs for a project: its workflows' shell steps, and its
//! agents' processes and the commands they run (BRUK-225). An app started from Finder has only
//! `/usr/bin:/bin:/usr/sbin:/sbin`, which misses where Homebrew, rustup, pnpm and the like put
//! their tools, so a project that inherits the host's `PATH` gives them the login shell's.

use std::path::PathBuf;

use super::login_shell::{LoginShellPathError, login_shell_path, user_login_shell};

/// Where the `PATH` of a project's commands comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CommandPath {
    /// Bruk's own `PATH`, as Bruk was started with it.
    #[default]
    Bruk,
    /// The login shell's ([`login_shell_path`]), else Bruk's own.
    LoginShell,
    /// This answer in place of the login shell's: for tests, which mustn't depend on the user's
    /// shell.
    Given(Result<Vec<PathBuf>, LoginShellPathError>),
}

impl CommandPath {
    /// The `PATH` a run or a chat turn gives its commands, read once as it starts. The first time
    /// Bruk asks the login shell, this waits for its answer, for up to
    /// [`LOGIN_SHELL_TIMEOUT`](super::LOGIN_SHELL_TIMEOUT).
    pub fn resolve(&self) -> ResolvedCommandPath {
        let answer = match self {
            Self::Bruk => return ResolvedCommandPath::default(),
            Self::LoginShell => login_shell_path(),
            Self::Given(answer) => answer.clone(),
        };
        let joined = answer.and_then(|dirs| {
            let failed = |reason: String| LoginShellPathError {
                shell: user_login_shell(),
                reason,
            };
            if dirs.is_empty() {
                return Err(failed("PATH isn't set".to_owned()));
            }
            std::env::join_paths(dirs)
                .map(|joined| joined.to_string_lossy().into_owned())
                .map_err(|err| failed(err.to_string()))
        });
        match joined {
            Ok(path) => ResolvedCommandPath::login_shell(path),
            Err(problem) => ResolvedCommandPath {
                login_shell: None,
                problem: Some(problem),
            },
        }
    }
}

/// The `PATH` a run or a chat turn gives its commands, as it was read when it started.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedCommandPath {
    /// The login shell's `PATH`, which commands get in place of Bruk's own. `None` leaves them
    /// Bruk's.
    pub login_shell: Option<String>,
    /// Why the login shell's `PATH` couldn't be read, when the project wanted it.
    pub problem: Option<LoginShellPathError>,
}

impl ResolvedCommandPath {
    /// Commands get `path`, the login shell's `PATH`, in place of Bruk's own.
    pub fn login_shell(path: impl Into<String>) -> Self {
        Self {
            login_shell: Some(path.into()),
            problem: None,
        }
    }

    /// The `PATH` a command gets when nothing else sets one: the login shell's, else Bruk's own.
    pub fn path(&self) -> String {
        self.login_shell.clone().unwrap_or_else(bruk_path)
    }

    /// Whether the project wanted the login shell's `PATH`, whether or not it could be read.
    pub fn wants_login_shell(&self) -> bool {
        self.login_shell.is_some() || self.problem.is_some()
    }

    /// What a run's steps or a chat say when the login shell's `PATH` couldn't be read.
    pub fn notice(&self) -> Option<String> {
        self.problem.as_ref().map(|problem| {
            format!(
                "Commands run with Bruk's own PATH ({}) because Bruk {problem}",
                bruk_path()
            )
        })
    }
}

/// Bruk's own `PATH`, as Bruk was started with it.
pub fn bruk_path() -> String {
    std::env::var_os("PATH")
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    fn problem(reason: &str) -> LoginShellPathError {
        LoginShellPathError {
            shell: PathBuf::from("/bin/zsh"),
            reason: reason.to_owned(),
        }
    }

    #[test]
    fn bruks_own_path_asks_nobody_and_says_nothing() {
        let resolved = CommandPath::Bruk.resolve();
        assert_eq!(resolved, ResolvedCommandPath::default());
        assert!(!resolved.wants_login_shell());
        assert_eq!(resolved.path(), bruk_path());
        assert_eq!(resolved.notice(), None);
    }

    #[test]
    fn the_login_shells_answer_is_joined_into_the_path_commands_get() {
        let resolved = CommandPath::Given(Ok(vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/Users/dev/Library/pnpm"),
            PathBuf::from("/usr/bin"),
        ]))
        .resolve();
        assert_eq!(
            resolved.login_shell.as_deref(),
            Some("/opt/homebrew/bin:/Users/dev/Library/pnpm:/usr/bin")
        );
        assert_eq!(
            resolved.path(),
            "/opt/homebrew/bin:/Users/dev/Library/pnpm:/usr/bin"
        );
        assert!(resolved.wants_login_shell());
        assert_eq!(resolved.notice(), None);
    }

    #[test]
    fn a_login_shell_that_cant_be_read_leaves_bruks_path_and_says_why() {
        let resolved = CommandPath::Given(Err(problem("it timed out after 10s"))).resolve();
        assert_eq!(resolved.login_shell, None);
        assert!(resolved.wants_login_shell());
        assert_eq!(resolved.path(), bruk_path());
        assert_eq!(
            resolved.notice().unwrap(),
            format!(
                "Commands run with Bruk's own PATH ({}) because Bruk couldn't read PATH from the login shell `/bin/zsh`: it timed out after 10s",
                bruk_path()
            )
        );
    }

    #[test]
    fn an_empty_answer_counts_as_no_path() {
        let resolved = CommandPath::Given(Ok(Vec::new())).resolve();
        assert_eq!(resolved.login_shell, None);
        assert_eq!(
            resolved.problem.map(|problem| problem.reason),
            Some("PATH isn't set".to_owned())
        );
        let colon = CommandPath::Given(Ok(vec![Path::new("/a:b").to_path_buf()])).resolve();
        assert_eq!(colon.login_shell, None);
        assert!(colon.problem.is_some());
    }
}
