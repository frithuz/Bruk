//! Git supplies names, renames, modes and original blobs. Keep uncommitted
//! bytes in memory only. Never write a worktree snapshot for a display diff.
use crate::git::{diff_git_command, mark_untracked_files};
use factory_secrets::SecretRedactor;
use factory_workflows::changes::{Coverage, File, Line, Patch};
use imara_diff::{Algorithm, Diff, InternedInput};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::Arc,
};

struct Image {
    name: String,
    mode: Option<String>,
    bytes: Arc<[u8]>,
    identity: Option<String>,
}

impl Image {
    fn new(name: String, mode: &str, bytes: Arc<[u8]>) -> Self {
        let mode = (mode != "000000").then(|| mode.to_owned());
        let identity = mode.as_ref().map(|_| hex::encode(Sha256::digest(&bytes)));
        Self {
            name,
            mode,
            bytes,
            identity,
        }
    }

    fn changed(&self, to: &Self) -> bool {
        (self.name.as_str(), &self.mode, &self.identity)
            != (to.name.as_str(), &to.mode, &to.identity)
    }

    fn compare(&self, to: &Self, redactor: &SecretRedactor, retain: bool) -> (File, Patch) {
        let binary = [self, to]
            .iter()
            .any(|image| image.bytes.contains(&0) || std::str::from_utf8(&image.bytes).is_err());
        let version = hex::encode(Sha256::digest(
            serde_json::to_vec(&(
                &self.name,
                &self.mode,
                &self.identity,
                &to.name,
                &to.mode,
                &to.identity,
            ))
            .expect("file metadata serializes"),
        ));
        let mut file = File {
            path: redactor.redact(&to.name),
            renamed_from: (self.name != to.name).then(|| redactor.redact(&self.name)),
            before_mode: self.mode.clone(),
            mode: to.mode.clone(),
            binary,
            additions: 0,
            deletions: 0,
            version,
            content: to.identity.clone(),
        };
        if binary || self.identity == to.identity {
            return (file, Patch::default());
        }
        let input = InternedInput::new(self.bytes.as_ref(), to.bytes.as_ref());
        let mut diff = Diff::compute(Algorithm::Histogram, &input);
        diff.postprocess_lines(&input);
        file.additions = diff.count_additions() as usize;
        file.deletions = diff.count_removals() as usize;
        let mut patch = Vec::new();
        if retain {
            let old = redactor.redact_lines(std::str::from_utf8(&self.bytes).expect("text"));
            let new = redactor.redact_lines(std::str::from_utf8(&to.bytes).expect("text"));
            let old: Vec<_> = old.split_inclusive('\n').collect();
            let new: Vec<_> = new.split_inclusive('\n').collect();
            let context = |a: u32, b: u32| {
                let left = old.get(a as usize);
                let right = new.get(b as usize);
                let safe = if left == right {
                    right.copied().unwrap_or("")
                } else {
                    "[redacted]"
                };
                Line {
                    old: Some(a + 1),
                    new: Some(b + 1),
                    text: safe.into(),
                }
            };
            let mut previous: Option<(u32, u32)> = None;
            for h in diff.hunks() {
                if let Some((a, b)) = previous {
                    let gap = h.before.start - a;
                    for i in 0..gap.min(3) {
                        patch.push(context(a + i, b + i));
                    }
                    for i in gap.saturating_sub(3).max(3)..gap {
                        patch.push(context(a + i, b + i));
                    }
                } else {
                    for i in (1..=h.before.start.min(3)).rev() {
                        patch.push(context(h.before.start - i, h.after.start - i));
                    }
                }
                previous = Some((h.before.end, h.after.end));
                for i in h.before {
                    patch.push(Line {
                        old: Some(i + 1),
                        new: None,
                        text: old.get(i as usize).copied().unwrap_or("[redacted]").into(),
                    });
                }
                for i in h.after {
                    patch.push(Line {
                        old: None,
                        new: Some(i + 1),
                        text: new.get(i as usize).copied().unwrap_or("[redacted]").into(),
                    });
                }
            }
            if let Some((a, b)) = previous {
                for i in 0..(input.before.len() as u32 - a).min(3) {
                    patch.push(context(a + i, b + i));
                }
            }
        }
        (file, Arc::new(patch))
    }
}

pub(super) struct Checkout {
    pub coverage: Coverage,
    // Key by original path to follow renames and whole-file reversions.
    files: BTreeMap<String, (Image, Image)>,
}

struct Raw {
    before: String,
    path: String,
    old_mode: String,
    mode: String,
    oid: String,
}

fn parse(bytes: &[u8]) -> Option<Vec<Raw>> {
    let mut records = bytes.split(|b| *b == 0);
    let mut files = vec![];
    let name = |p: &[u8]| {
        let s = std::str::from_utf8(p).ok()?;
        Path::new(s)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
            .then(|| s.to_owned())
    };
    while let Some(header) = records.next().filter(|b| !b.is_empty()) {
        let fields = std::str::from_utf8(header)
            .ok()?
            .strip_prefix(':')?
            .split_whitespace()
            .collect::<Vec<_>>();
        let [old_mode, mode, oid, _, status] = fields.as_slice() else {
            return None;
        };
        let before = name(records.next()?)?;
        let path = if status.starts_with('R') {
            name(records.next()?)?
        } else {
            before.clone()
        };
        if !matches!(status.as_bytes()[0], b'A' | b'D' | b'R' | b'M' | b'T') {
            return None;
        }
        files.push(Raw {
            before,
            path,
            old_mode: old_mode.to_string(),
            mode: mode.to_string(),
            oid: oid.to_string(),
        });
    }
    Some(files)
}

fn originals(dir: &Path, files: &[Raw]) -> Option<BTreeMap<String, Arc<[u8]>>> {
    let mut values = BTreeMap::new();
    let ids = files
        .iter()
        .filter(|f| f.old_mode != "000000")
        .map(|f| &f.oid)
        .collect::<BTreeSet<_>>();
    if ids.is_empty() {
        return Some(values);
    }
    let input = ids.iter().map(|id| format!("{id}\n")).collect::<String>();
    let output = diff_git_command(dir, &["cat-file", "--batch"], None)
        .stdin_bytes(input)
        .run()
        .ok()?;
    if !output.success() || output.output_incomplete {
        return None;
    }
    let mut data = &output.stdout[..];
    for id in ids {
        let offset = data.iter().position(|b| *b == b'\n')?;
        let header = std::str::from_utf8(&data[..offset]).ok()?;
        let size: usize = header.strip_prefix(&format!("{id} blob "))?.parse().ok()?;
        data = &data[offset + 1..];
        values.insert(id.clone(), Arc::from(data.get(..size)?));
        data = data.get(size..)?.strip_prefix(b"\n")?;
    }
    Some(values)
}

fn current(dir: &Path, raw: &Raw) -> Option<Arc<[u8]>> {
    if raw.mode == "000000" {
        return Some(Arc::default());
    }
    let path = dir.join(&raw.path);
    let meta = path.symlink_metadata().ok()?;
    if meta.is_symlink() && raw.mode == "120000" {
        return Some(Arc::from(
            fs::read_link(path).ok()?.as_os_str().as_encoded_bytes(),
        ));
    }
    if !meta.is_file() || !raw.mode.starts_with("100") {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path).ok()?;
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut data).ok()?;
    Some(data.into())
}

impl Checkout {
    pub fn capture(dir: &Path, base: Option<&str>, scratch: &Path) -> Self {
        let mut snapshot = Self {
            coverage: Coverage::Unavailable,
            files: Default::default(),
        };
        let Some(base) = base else { return snapshot };
        let index = scratch.with_extension("review-index");
        let prepared = mark_untracked_files(dir, &index).is_ok();
        let result = diff_git_command(
            dir,
            &[
                "diff",
                "--raw",
                "--no-abbrev",
                "--no-ext-diff",
                "--no-textconv",
                "--find-renames",
                "--ita-invisible-in-index",
                "-z",
                base,
                "--",
            ],
            prepared.then_some(index.as_path()),
        )
        .run();
        let _ = fs::remove_file(&index);
        let Ok(out) = result else { return snapshot };
        if !out.success() || out.output_incomplete {
            return snapshot;
        }
        let Some(files) = parse(&out.stdout) else {
            return snapshot;
        };
        let Some(originals) = originals(dir, &files) else {
            return snapshot;
        };
        snapshot.coverage = if prepared {
            Coverage::Complete
        } else {
            Coverage::Partial
        };
        for raw in files {
            let Some(data) = current(dir, &raw) else {
                snapshot.coverage = Coverage::Partial;
                continue;
            };
            let old = Image::new(
                raw.before.clone(),
                &raw.old_mode,
                originals.get(&raw.oid).cloned().unwrap_or_default(),
            );
            let new = Image::new(raw.path, &raw.mode, data);
            if snapshot.files.insert(raw.before, (old, new)).is_some() {
                snapshot.coverage = Coverage::Partial;
            }
        }
        snapshot
    }

    pub fn changes(
        &self,
        redactor: &SecretRedactor,
        retain: bool,
    ) -> (Vec<File>, BTreeMap<String, Patch>) {
        let mut files = vec![];
        let mut patches = BTreeMap::new();
        for (old, new) in self.files.values() {
            let (file, patch) = old.compare(new, redactor, retain);
            if retain {
                patches.insert(file.version.clone(), patch);
            }
            files.push(file);
        }
        (files, patches)
    }

    pub fn since(&self, before: &Self, redactor: &SecretRedactor) -> Vec<File> {
        let names = before
            .files
            .keys()
            .chain(self.files.keys())
            .collect::<BTreeSet<_>>();
        names
            .into_iter()
            .filter_map(|name| {
                let initial = before.files.get(name);
                let final_ = self.files.get(name);
                let old = initial
                    .map(|(_, to)| to)
                    .or_else(|| final_.map(|(base, _)| base))?;
                let new = final_
                    .map(|(_, to)| to)
                    .or_else(|| initial.map(|(base, _)| base))?;
                old.changed(new)
                    .then(|| old.compare(new, redactor, false).0)
            })
            .collect()
    }
}
