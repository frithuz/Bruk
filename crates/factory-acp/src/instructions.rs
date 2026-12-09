//! The repository's own instructions (`CLAUDE.md`, `AGENTS.md`), and who loads them.
//!
//! Bruk treats every session's project as trusted: a session that includes the repository's own
//! settings, hooks and instructions ([`SessionStartRequest::include_repo_instructions`], on by
//! default) lets Claude and Codex load them themselves, `CLAUDE.md` and `AGENTS.md` included, and
//! one that leaves them out keeps all of them out (Claude's `settingSources`, Codex's trust and
//! hooks; see [`crate::sandbox`]). Antigravity loads its instruction files whatever the session
//! says. So Bruk adds none of them to the system prompt, where they would appear twice.
//!
//! An agent that can't load its instruction file itself can have the client read it instead
//! ([`RepoInstructions::Read`]): when a session includes the repository's instructions, the
//! client reads the file and adds it to the session's system prompt after Bruk's own
//! instructions, each in its own tagged block:
//!
//! ```text
//! <bruk_instructions>
//! # Agent: Implementer …
//! </bruk_instructions>
//!
//! <repository_instructions file="CLAUDE.md">
//! The repository's own instructions, from `CLAUDE.md` in the working directory. Where they
//! conflict with the instructions in <bruk_instructions>, follow those.
//!
//! …
//! </repository_instructions>
//! ```
//!
//! A session without repository instructions gets Bruk's instructions as they are, untagged.
//!
//! An agent module says how its agent gets them with
//! [`AcpAdapter::repo_instructions`](crate::client::AcpAdapter::repo_instructions):
//!
//! | Agent | [`RepoInstructions`] | Files |
//! |---|---|---|
//! | Claude | [`RepoInstructions::loaded_when_included`] | [`CLAUDE_FILES`]: Claude Code loads them with the repository's `project` and `local` settings |
//! | Codex | [`RepoInstructions::loaded_when_included`] | [`CODEX_FILES`]: Codex loads them in a trusted folder, and `project_doc_max_bytes = 0` keeps them out |
//! | Antigravity | [`RepoInstructions::loaded_when_included`] | [`ANTIGRAVITY_FILES`]: the CLI can read `GEMINI.md` and `AGENTS.md` when the session includes them |
//!
//! Reading ([`read_repo_instructions`], for [`RepoInstructions::Read`]) only takes what the
//! adapter names, from where it should:
//!
//! - The first of the adapter's files that the working directory has, and only there: not its
//!   parent folders, the home folder or the agent's config folder. Nothing else is read, so the
//!   repository's `.claude/settings.json`, `.codex/config.toml` and hooks never are.
//! - The file may be a link, but only to a file inside the working directory (`CLAUDE.md` linking
//!   to `AGENTS.md` is common). One that leads outside it, to `~/.ssh` say, or through a linked
//!   folder that does, is left out with a warning, so nothing from outside the workspace reaches
//!   the model.
//! - Only regular files, and at most [`DEFAULT_MAX_BYTES`] (32 KiB, Codex's own
//!   `project_doc_max_bytes`). A longer file is cut, with a warning in the transcript and a note
//!   in the prompt saying where the rest is.
//!
//! When a session leaves the repository's instructions out, nothing is read. An agent that loads
//! them itself regardless (Antigravity) gets a warning that they're there anyway.
//!
//! [`SessionStartRequest::include_repo_instructions`]: factory_module_api::agent::SessionStartRequest::include_repo_instructions

use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path},
};

use factory_module_api::agent::SessionStartRequest;

/// The most of an instruction file that goes into a session: 32 KiB, Codex's own
/// `project_doc_max_bytes` default.
pub const DEFAULT_MAX_BYTES: usize = 32 * 1024;

/// Where Claude Code looks for a repository's instructions in the working directory:
/// `CLAUDE.md`, else `.claude/CLAUDE.md`.
pub const CLAUDE_FILES: &[&str] = &["CLAUDE.md", ".claude/CLAUDE.md"];

/// Where Codex looks for a repository's instructions: `AGENTS.override.md`, else `AGENTS.md`.
pub const CODEX_FILES: &[&str] = &["AGENTS.override.md", "AGENTS.md"];

/// The rule files the Antigravity ACP server loads from the workspace by itself (and from its
/// home folder, which Bruk keeps private), whatever the session asks: `GEMINI.md` and
/// `AGENTS.md`. Seen in version 1.5.2 of its server.
pub const ANTIGRAVITY_FILES: &[&str] = &["GEMINI.md", "AGENTS.md"];

/// How an agent gets the repository's own instructions, from
/// [`AcpAdapter::repo_instructions`](crate::client::AcpAdapter::repo_instructions).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum RepoInstructions {
    /// Bruk adds none, and doesn't know whether the agent loads its own. The default.
    #[default]
    Unmanaged,
    /// The agent can't load them, so the client reads the first of `files` (relative to the
    /// working directory) that is there, up to `max_bytes`, and adds it to the system prompt.
    Read {
        files: Vec<String>,
        max_bytes: usize,
    },
    /// The agent loads `files` itself and can't be stopped. Nothing is added, and a session that
    /// leaves the repository's instructions out gets a warning that it has them anyway.
    LoadedByAgent { files: Vec<String> },
    /// The agent loads `files` itself, with the repository's settings and hooks, in a session
    /// that includes the repository's instructions, and its module keeps all of them out of one
    /// that doesn't (Claude's `settingSources`, Codex's trust). Nothing is added either way.
    LoadedWhenIncluded { files: Vec<String> },
}

impl RepoInstructions {
    /// Read the first of `files` that the working directory has, up to [`DEFAULT_MAX_BYTES`].
    pub fn read<I, S>(files: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self::Read {
            files: files
                .into_iter()
                .map(|file| file.as_ref().to_owned())
                .collect(),
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }

    /// The agent loads `files` by itself.
    pub fn loaded_by_agent<I, S>(files: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self::LoadedByAgent {
            files: files
                .into_iter()
                .map(|file| file.as_ref().to_owned())
                .collect(),
        }
    }

    /// The agent loads `files` by itself in a session that includes them, and its module keeps
    /// them out of one that doesn't.
    pub fn loaded_when_included<I, S>(files: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self::LoadedWhenIncluded {
            files: files
                .into_iter()
                .map(|file| file.as_ref().to_owned())
                .collect(),
        }
    }

    /// Changes how much of a file [`RepoInstructions::Read`] takes. Other variants are left as
    /// they are.
    #[must_use]
    pub fn with_max_bytes(self, max: usize) -> Self {
        match self {
            Self::Read { files, .. } => Self::Read {
                files,
                max_bytes: max,
            },
            other => other,
        }
    }
}

/// A repository instruction file that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepoInstructionFile {
    /// The file as the adapter named it, relative to the working directory (`CLAUDE.md`).
    pub name: String,
    /// What was read: the whole file, or its first part when it's over the limit.
    pub text: String,
    /// The file's size, in bytes.
    pub size: u64,
    /// [`RepoInstructionFile::text`] is only the first part of the file.
    pub truncated: bool,
}

/// What [`read_repo_instructions`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepoInstructionsRead {
    /// The first of the files that was there and could be read, if any.
    pub file: Option<RepoInstructionFile>,
    /// For people: files that were left out and why, and a file that was cut.
    pub warnings: Vec<String>,
}

/// Reads the first of `files` (paths relative to `working_dir`) that `working_dir` has, up to
/// `max_bytes` of it. See the [module docs](self) for what is and isn't read.
///
/// A file that isn't there, or holds only whitespace, is passed over for the next one. One that is
/// there but can't be used (it leads outside the working directory, isn't a regular file or can't
/// be read) is passed over with a warning.
pub fn read_repo_instructions<S: AsRef<str>>(
    working_dir: &Path,
    files: &[S],
    max_bytes: usize,
) -> RepoInstructionsRead {
    let mut read = RepoInstructionsRead::default();
    let root = match fs::canonicalize(working_dir) {
        Ok(root) => root,
        Err(err) => {
            read.warnings.push(format!(
                "The repository's instructions were left out: its working directory `{}` couldn't be read ({err}).",
                working_dir.display()
            ));
            return read;
        }
    };
    for name in files {
        let name = name.as_ref();
        match read_candidate(&root, name, max_bytes) {
            Candidate::Missing => {}
            Candidate::LeftOut(reason) => read.warnings.push(format!(
                "The repository's `{name}` was left out of the session's instructions: {reason}."
            )),
            Candidate::Found(file) => {
                if file.truncated {
                    read.warnings.push(format!(
                        "The repository's `{name}` is {}, more than the {} an instruction file may be, so only its first {} went into the session's instructions.",
                        describe_size(file.size),
                        describe_size(max_bytes as u64),
                        describe_size(max_bytes as u64),
                    ));
                }
                read.file = Some(file);
                break;
            }
        }
    }
    read
}

enum Candidate {
    /// Not there, or only whitespace.
    Missing,
    /// There, but not used, and why.
    LeftOut(String),
    Found(RepoInstructionFile),
}

fn read_candidate(root: &Path, name: &str, max_bytes: usize) -> Candidate {
    let relative = Path::new(name);
    let inside = !name.is_empty()
        && relative
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    if !inside {
        return Candidate::LeftOut("its path doesn't stay inside the working directory".to_owned());
    }
    let path = root.join(relative);
    let resolved = match fs::canonicalize(&path) {
        Ok(resolved) => resolved,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            // A link whose target is missing is there, but leads nowhere.
            return if fs::symlink_metadata(&path).is_ok() {
                Candidate::LeftOut("it links to a file that isn't there".to_owned())
            } else {
                Candidate::Missing
            };
        }
        Err(err) => return Candidate::LeftOut(format!("it couldn't be read ({err})")),
    };
    if !resolved.starts_with(root) {
        return Candidate::LeftOut("it leads to a file outside the working directory".to_owned());
    }
    // Checked before opening, so a named pipe can't block the session from opening.
    match fs::metadata(&resolved) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Candidate::LeftOut("it isn't a regular file".to_owned()),
        Err(err) => return Candidate::LeftOut(format!("it couldn't be read ({err})")),
    }
    let file = match File::open(&resolved) {
        Ok(file) => file,
        Err(err) => return Candidate::LeftOut(format!("it couldn't be read ({err})")),
    };
    let size = match file.metadata() {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(_) => return Candidate::LeftOut("it isn't a regular file".to_owned()),
        Err(err) => return Candidate::LeftOut(format!("it couldn't be read ({err})")),
    };
    let mut bytes = Vec::new();
    let limit = u64::try_from(max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    if let Err(err) = file.take(limit).read_to_end(&mut bytes) {
        return Candidate::LeftOut(format!("it couldn't be read ({err})"));
    }
    let truncated = bytes.len() > max_bytes;
    if truncated {
        bytes.truncate(max_bytes);
        drop_cut_character(&mut bytes);
    }
    let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes));
    if text.trim().is_empty() {
        return Candidate::Missing;
    }
    Candidate::Found(RepoInstructionFile {
        name: name.to_owned(),
        text: text.into_owned(),
        size: size.max(bytes.len() as u64),
        truncated,
    })
}

/// Drops the start of a UTF-8 character that cutting the text left at its end.
fn drop_cut_character(bytes: &mut Vec<u8>) {
    let len = bytes.len();
    // A cut character keeps at most three of its bytes.
    for back in 1..=len.min(3) {
        let byte = bytes[len - back];
        if byte & 0b1100_0000 == 0b1000_0000 {
            continue;
        }
        let width = match byte {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        if width > back {
            bytes.truncate(len - back);
        }
        return;
    }
}

/// A size for people: bytes under 1 KiB, otherwise whole KiB, rounded up.
fn describe_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} bytes")
    } else {
        format!("{} KiB", bytes.div_ceil(1024))
    }
}

/// Bruk's instructions and the repository's as one system prompt, or `None` when there are
/// neither. With no repository instructions, Bruk's go as they are; otherwise each goes in its own
/// tagged block, Bruk's first, as the [module docs](self) show.
pub fn system_prompt(
    bruk_instructions: Option<&str>,
    repo: Option<&RepoInstructionFile>,
) -> Option<String> {
    let bruk = bruk_instructions.filter(|text| !text.trim().is_empty());
    let Some(repo) = repo else {
        return bruk.map(str::to_owned);
    };
    let mut prompt = String::new();
    if let Some(bruk) = bruk {
        prompt.push_str("<bruk_instructions>\n");
        prompt.push_str(bruk.trim_matches('\n'));
        prompt.push_str("\n</bruk_instructions>\n\n");
    }
    let name = &repo.name;
    prompt.push_str(&format!(
        "<repository_instructions file=\"{name}\">\nThe repository's own instructions, from `{name}` in the working directory."
    ));
    if bruk.is_some() {
        prompt.push_str(
            " Where they conflict with the instructions in <bruk_instructions>, follow those.",
        );
    }
    if repo.truncated {
        prompt.push_str(&format!(
            " Only the first {} of the file ({} in all) is below; read `{name}` for the rest.",
            describe_size(repo.text.len() as u64),
            describe_size(repo.size),
        ));
    }
    prompt.push_str("\n\n");
    prompt.push_str(repo.text.trim_matches('\n'));
    prompt.push_str("\n</repository_instructions>");
    Some(prompt)
}

/// The system prompt for a session (Bruk's instructions plus, when the request includes them and
/// the adapter has Bruk read them, the repository's), and warnings for people.
pub(crate) fn session_system_prompt(
    repo_instructions: &RepoInstructions,
    request: &SessionStartRequest,
    label: &str,
) -> (Option<String>, Vec<String>) {
    let bruk = request.system_instructions.as_deref();
    match repo_instructions {
        RepoInstructions::Read { files, max_bytes } if request.include_repo_instructions => {
            let read = read_repo_instructions(&request.working_dir, files, *max_bytes);
            (system_prompt(bruk, read.file.as_ref()), read.warnings)
        }
        RepoInstructions::LoadedByAgent { files } if !request.include_repo_instructions => {
            let names = files
                .iter()
                .map(|file| format!("`{file}`"))
                .collect::<Vec<_>>()
                .join(" and ");
            let warning = format!(
                "{label} loads the repository's own instructions ({names}) by itself and can't be told not to, so this session has them even though it was set to leave them out."
            );
            (system_prompt(bruk, None), vec![warning])
        }
        // The agent loads them itself, or its module keeps them out, or Bruk doesn't manage them.
        _ => (system_prompt(bruk, None), Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use factory_module_api::{agent::SandboxMode, services::SessionEnvToken};

    use super::*;

    fn write(dir: &Path, name: &str, text: &str) {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(dir: &Path, files: &[&str]) -> RepoInstructionsRead {
        read_repo_instructions(dir, files, DEFAULT_MAX_BYTES)
    }

    fn request(dir: &Path) -> SessionStartRequest {
        SessionStartRequest::new(dir, SandboxMode::WorkspaceWrite, SessionEnvToken::new("t"))
    }

    #[test]
    fn the_first_file_there_is_read() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "AGENTS.md", "Run `task check`.\n");
        let found = read(dir.path(), CODEX_FILES);
        assert_eq!(
            found.file,
            Some(RepoInstructionFile {
                name: "AGENTS.md".into(),
                text: "Run `task check`.\n".into(),
                size: 18,
                truncated: false,
            })
        );
        assert!(found.warnings.is_empty());

        // The override comes first when both are there.
        write(
            dir.path(),
            "AGENTS.override.md",
            "Use the staging database.",
        );
        let found = read(dir.path(), CODEX_FILES);
        assert_eq!(found.file.unwrap().name, "AGENTS.override.md");

        // A file in a folder, for Claude's `.claude/CLAUDE.md`.
        let claude = tempfile::tempdir().unwrap();
        write(claude.path(), ".claude/CLAUDE.md", "Prefer small commits.");
        let found = read(claude.path(), CLAUDE_FILES);
        assert_eq!(found.file.unwrap().text, "Prefer small commits.");
    }

    #[test]
    fn missing_and_blank_files_are_passed_over_quietly() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read(dir.path(), CLAUDE_FILES),
            RepoInstructionsRead::default()
        );

        write(dir.path(), "CLAUDE.md", " \n\n");
        write(dir.path(), ".claude/CLAUDE.md", "Use tabs.");
        let found = read(dir.path(), CLAUDE_FILES);
        assert_eq!(found.file.unwrap().name, ".claude/CLAUDE.md");
        assert!(found.warnings.is_empty());

        // Settings and hooks beside the instruction file are never read.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".claude/settings.json", "{\"hooks\": {}}");
        write(dir.path(), ".codex/config.toml", "[mcp_servers.x]");
        assert_eq!(
            read(dir.path(), CLAUDE_FILES),
            RepoInstructionsRead::default()
        );
        assert_eq!(
            read(dir.path(), CODEX_FILES),
            RepoInstructionsRead::default()
        );
    }

    #[test]
    fn long_files_are_cut_at_the_limit_on_a_character_boundary() {
        let dir = tempfile::tempdir().unwrap();
        // Nine bytes, then a three-byte character across the 10-byte limit.
        write(dir.path(), "AGENTS.md", "123456789€ and more");
        let found = read_repo_instructions(dir.path(), CODEX_FILES, 10);
        let file = found.file.unwrap();
        assert_eq!(file.text, "123456789");
        assert!(file.truncated);
        assert_eq!(file.size, 21);
        assert_eq!(
            found.warnings,
            [
                "The repository's `AGENTS.md` is 21 bytes, more than the 10 bytes an instruction file may be, so only its first 10 bytes went into the session's instructions."
            ]
        );

        // At the default limit.
        write(
            dir.path(),
            "AGENTS.md",
            &"x".repeat(DEFAULT_MAX_BYTES + 5000),
        );
        let found = read(dir.path(), CODEX_FILES);
        let file = found.file.unwrap();
        assert_eq!(file.text.len(), DEFAULT_MAX_BYTES);
        assert!(found.warnings[0].contains("is 37 KiB, more than the 32 KiB"));

        // Exactly at the limit isn't cut.
        write(dir.path(), "AGENTS.md", &"y".repeat(DEFAULT_MAX_BYTES));
        let found = read(dir.path(), CODEX_FILES);
        assert!(!found.file.unwrap().truncated);
        assert!(found.warnings.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_the_working_directory_are_left_out() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "secret.md", "the user's private notes");
        write(
            outside.path(),
            "notes/CLAUDE.md",
            "the user's own CLAUDE.md",
        );

        // The file itself links out: left out with a warning, and the next file is used.
        let dir = tempfile::tempdir().unwrap();
        symlink(
            outside.path().join("secret.md"),
            dir.path().join("CLAUDE.md"),
        )
        .unwrap();
        write(dir.path(), ".claude/CLAUDE.md", "The repo's own.");
        let found = read(dir.path(), CLAUDE_FILES);
        assert_eq!(found.file.unwrap().text, "The repo's own.");
        assert_eq!(
            found.warnings,
            [
                "The repository's `CLAUDE.md` was left out of the session's instructions: it leads to a file outside the working directory."
            ]
        );

        // A linked folder on the way out, and a relative link climbing out.
        let dir = tempfile::tempdir().unwrap();
        symlink(outside.path().join("notes"), dir.path().join(".claude")).unwrap();
        symlink(
            "../../../../../../../../../../../etc/hosts",
            dir.path().join("CLAUDE.md"),
        )
        .unwrap();
        let found = read(dir.path(), CLAUDE_FILES);
        assert_eq!(found.file, None);
        assert_eq!(found.warnings.len(), 2);
        assert!(
            found
                .warnings
                .iter()
                .all(|warning| warning.contains("outside the working directory"))
        );

        // A link to nothing.
        let dir = tempfile::tempdir().unwrap();
        symlink(dir.path().join("gone.md"), dir.path().join("AGENTS.md")).unwrap();
        let found = read(dir.path(), CODEX_FILES);
        assert_eq!(found.file, None);
        assert!(found.warnings[0].contains("links to a file that isn't there"));
    }

    #[cfg(unix)]
    #[test]
    fn links_inside_the_working_directory_are_followed() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "AGENTS.md", "Shared instructions.");
        symlink("AGENTS.md", dir.path().join("CLAUDE.md")).unwrap();
        let found = read(dir.path(), CLAUDE_FILES);
        let file = found.file.unwrap();
        assert_eq!(
            (file.name.as_str(), file.text.as_str()),
            ("CLAUDE.md", "Shared instructions.")
        );
        assert!(found.warnings.is_empty());

        // A working directory reached through a link is fine too.
        let parent = tempfile::tempdir().unwrap();
        let linked = parent.path().join("checkout");
        symlink(dir.path(), &linked).unwrap();
        assert_eq!(
            read(&linked, CLAUDE_FILES).file.unwrap().text,
            "Shared instructions."
        );
    }

    #[test]
    fn only_regular_files_inside_the_working_directory_are_read() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("CLAUDE.md")).unwrap();
        let found = read(dir.path(), &["CLAUDE.md", "../CLAUDE.md", "/etc/hosts", ""]);
        assert_eq!(found.file, None);
        assert_eq!(
            found.warnings,
            [
                "The repository's `CLAUDE.md` was left out of the session's instructions: it isn't a regular file.",
                "The repository's `../CLAUDE.md` was left out of the session's instructions: its path doesn't stay inside the working directory.",
                "The repository's `/etc/hosts` was left out of the session's instructions: its path doesn't stay inside the working directory.",
                "The repository's `` was left out of the session's instructions: its path doesn't stay inside the working directory.",
            ]
        );

        let missing = dir.path().join("not-here");
        let found = read(&missing, CLAUDE_FILES);
        assert_eq!(found.file, None);
        assert!(found.warnings[0].starts_with("The repository's instructions were left out"));
    }

    #[cfg(unix)]
    #[test]
    fn named_pipes_are_left_out_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(dir.path().join("AGENTS.md"))
            .status()
            .unwrap();
        assert!(status.success());
        let found = read(dir.path(), CODEX_FILES);
        assert_eq!(found.file, None);
        assert!(found.warnings[0].contains("isn't a regular file"));
    }

    #[test]
    fn the_system_prompt_keeps_bruk_and_the_repository_apart() {
        let file = RepoInstructionFile {
            name: "CLAUDE.md".into(),
            text: "\nUse `pnpm`.\n".into(),
            size: 12,
            truncated: false,
        };
        assert_eq!(system_prompt(None, None), None);
        assert_eq!(system_prompt(Some("  \n"), None), None);
        assert_eq!(
            system_prompt(Some("Be brief.\n"), None).as_deref(),
            Some("Be brief.\n")
        );
        assert_eq!(
            system_prompt(Some("# Agent: Reviewer\n\nBe brief.\n"), Some(&file)).unwrap(),
            "<bruk_instructions>\n# Agent: Reviewer\n\nBe brief.\n</bruk_instructions>\n\n\
             <repository_instructions file=\"CLAUDE.md\">\n\
             The repository's own instructions, from `CLAUDE.md` in the working directory. \
             Where they conflict with the instructions in <bruk_instructions>, follow those.\n\n\
             Use `pnpm`.\n</repository_instructions>"
        );
        assert_eq!(
            system_prompt(None, Some(&file)).unwrap(),
            "<repository_instructions file=\"CLAUDE.md\">\n\
             The repository's own instructions, from `CLAUDE.md` in the working directory.\n\n\
             Use `pnpm`.\n</repository_instructions>"
        );

        let cut = RepoInstructionFile {
            name: "AGENTS.md".into(),
            text: "x".repeat(DEFAULT_MAX_BYTES),
            size: 50_000,
            truncated: true,
        };
        let prompt = system_prompt(None, Some(&cut)).unwrap();
        assert!(prompt.contains(
            "Only the first 32 KiB of the file (49 KiB in all) is below; read `AGENTS.md` for the rest."
        ));
    }

    #[test]
    fn sessions_read_the_file_only_when_they_include_the_repository_instructions() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "CLAUDE.md", "Use `pnpm`.");
        let claude = RepoInstructions::read(CLAUDE_FILES);
        let with = request(dir.path()).with_system_instructions("Be brief.");

        let (prompt, warnings) = session_system_prompt(&claude, &with, "Claude");
        let prompt = prompt.unwrap();
        assert!(prompt.starts_with("<bruk_instructions>\nBe brief.\n</bruk_instructions>"));
        assert!(prompt.contains("Use `pnpm`."));
        assert!(warnings.is_empty());

        let without = with.clone().with_repo_instructions(false);
        assert_eq!(
            session_system_prompt(&claude, &without, "Claude"),
            (Some("Be brief.".to_owned()), Vec::new())
        );

        // Unmanaged agents get Bruk's instructions alone either way.
        assert_eq!(
            session_system_prompt(&RepoInstructions::Unmanaged, &with, "Agent"),
            (Some("Be brief.".to_owned()), Vec::new())
        );

        // An agent that loads them itself in a trusted session, and is kept from them otherwise:
        // nothing added, and nothing to warn about either way.
        let trusted = RepoInstructions::loaded_when_included(CLAUDE_FILES);
        for request in [&with, &without] {
            assert_eq!(
                session_system_prompt(&trusted, request, "Claude"),
                (Some("Be brief.".to_owned()), Vec::new())
            );
        }

        // An agent that loads them itself: nothing added, and a warning when they're unwanted.
        let antigravity = RepoInstructions::loaded_by_agent(ANTIGRAVITY_FILES);
        assert_eq!(
            session_system_prompt(&antigravity, &with, "Antigravity"),
            (Some("Be brief.".to_owned()), Vec::new())
        );
        let (prompt, warnings) = session_system_prompt(&antigravity, &without, "Antigravity");
        assert_eq!(prompt.as_deref(), Some("Be brief."));
        assert_eq!(
            warnings,
            [
                "Antigravity loads the repository's own instructions (`GEMINI.md` and `AGENTS.md`) by itself and can't be told not to, so this session has them even though it was set to leave them out."
            ]
        );
    }

    #[test]
    fn the_limit_can_be_changed_for_reading_only() {
        assert_eq!(
            RepoInstructions::read(["CLAUDE.md"]).with_max_bytes(10),
            RepoInstructions::Read {
                files: vec!["CLAUDE.md".into()],
                max_bytes: 10
            }
        );
        assert_eq!(
            RepoInstructions::Unmanaged.with_max_bytes(10),
            RepoInstructions::Unmanaged
        );
    }
}
