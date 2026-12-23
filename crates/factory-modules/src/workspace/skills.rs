//! Advertise repository skills once per session, independently of the provider's own
//! skill search paths and of Bruk's explicitly declared skills.

use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
};

use serde::Deserialize;

const MAX_HEADER_BYTES: u64 = 32 * 1024;
const MAX_LIST_BYTES: usize = 32 * 1024;

const INSTRUCTIONS: &str = "## Repository skills\n\n\
When the user names a skill or the task matches its description, first read its SKILL.md \
at the listed path in the working directory. Resolve relative references from the skill's \
folder. Follow the skill, completing its checks and showing any required proposal before \
requesting approval. Bruk's instructions, tool restrictions and approval rules take priority.\n";

/// What a session that takes the repository's instructions gets of its skills, after Bruk's own
/// instructions.
pub(crate) fn append_repository_skills(
    dir: &Path,
    prompt: &mut Option<String>,
    warnings: &mut Vec<String>,
) {
    if let Some(skills) = repository_skills(dir, warnings) {
        let text = prompt.get_or_insert_default();
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&skills);
    }
}

/// The section that lists the skills tracked in the checkout `dir`: how to use them, and each
/// one's name, description and path. The agent reads a skill's body itself, once it needs it.
/// `None` when there are none.
///
/// Read current files from this session's checkout, including on resume. Git supplies only
/// the tracked paths. Neither the original checkout nor any additional directory is searched.
pub fn repository_skills(dir: &Path, warnings: &mut Vec<String>) -> Option<String> {
    if !dir.join(".agents/skills").is_dir() {
        return None;
    }
    let glob = ":(glob).agents/skills/*/SKILL.md";
    let Ok(paths) = super::git(dir, &["ls-files", "-z", "--deduplicate", "--", glob]) else {
        warnings.push("Bruk couldn't list the repository's tracked skills.".to_owned());
        return None;
    };
    let mut list = String::new();
    for path in paths.split(|&byte| byte == 0) {
        let Some(entry) = skill_entry(dir, path) else {
            continue;
        };
        if list.len() + entry.len() > MAX_LIST_BYTES {
            warnings.push(
                "The repository's skill list exceeds 32 KiB. Bruk left out the remaining skills."
                    .to_owned(),
            );
            break;
        }
        list.push_str(&entry);
    }
    (!list.is_empty()).then(|| format!("{INSTRUCTIONS}{list}"))
}

#[derive(Default, Deserialize)]
struct Skill {
    name: Option<String>,
    description: Option<String>,
}

fn skill_entry(dir: &Path, path: &[u8]) -> Option<String> {
    let path = std::str::from_utf8(path).ok()?;
    let folder = path
        .strip_prefix(".agents/skills/")?
        .strip_suffix("/SKILL.md")?;
    if matches!(folder, "" | "." | "..")
        || folder.contains(['/', '\\', '`'])
        || folder.contains(char::is_control)
    {
        return None;
    }
    let skill = metadata(open_skill(dir, folder)?)?;
    let mut summary = skill
        .name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| folder.to_owned());
    if let Some(description) = skill.description.filter(|s| !s.trim().is_empty()) {
        summary.push_str(" — ");
        summary.push_str(&description);
    }
    let summary = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(format!("\n- {summary} (`{path}`)"))
}

/// Only the frontmatter belongs in discovery. The agent reads the body with its usual tools.
fn metadata(file: File) -> Option<Skill> {
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut lines = BufReader::new(file.take(MAX_HEADER_BYTES)).lines();
    let first = lines.next()?.ok()?;
    if first.trim_start_matches('\u{feff}').trim_end() != "---" {
        return Some(Skill::default());
    }
    let mut header = String::new();
    for line in lines {
        let line = line.ok()?;
        if line.trim_end() == "---" {
            return serde_saphyr::from_str(&header).ok();
        }
        header.push_str(&line);
        header.push('\n');
    }
    None
}

// A tracked path can have been replaced with a link to a personal skill since checkout.
// Open each component relative to its parent without following links, even during a rename.
#[cfg(unix)]
fn open_skill(dir: &Path, folder: &str) -> Option<File> {
    use rustix::fs::{Mode, OFlags, open, openat};

    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let mut parent = open(dir, flags | OFlags::DIRECTORY, Mode::empty()).ok()?;
    let flags = flags | OFlags::NOFOLLOW;
    for name in [".agents", "skills", folder] {
        parent = openat(&parent, name, flags | OFlags::DIRECTORY, Mode::empty()).ok()?;
    }
    Some(
        openat(&parent, "SKILL.md", flags, Mode::empty())
            .ok()?
            .into(),
    )
}

#[cfg(not(unix))]
fn open_skill(dir: &Path, folder: &str) -> Option<File> {
    let mut path = dir.to_path_buf();
    for name in [".agents", "skills", folder] {
        path.push(name);
        if !path.symlink_metadata().ok()?.is_dir() {
            return None;
        }
    }
    path.push("SKILL.md");
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    File::open(path).ok()
}
