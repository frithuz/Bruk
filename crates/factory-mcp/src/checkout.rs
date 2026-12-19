//! Only read definition files relative to a pinned directory handle.
use cap_primitives::fs as at;
use factory_workflows::{
    BRUK_CONFIG_DIR, BRUK_MANIFEST_FILE, BrukManifest, ModuleSource, validate_identifier,
};
use std::{
    fs::File,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
pub struct Checkout {
    root: Arc<File>,
    path: PathBuf,
}

pub struct Chart {
    pub pack: Option<String>,
    pub composite: bool,
    pub file: PathBuf,
    pub yaml: String,
}

#[derive(Default)]
pub struct Sources {
    pub manifest: BrukManifest,
    pub charts: Vec<Chart>,
    pub issues: std::collections::BTreeSet<&'static str>,
    bytes: usize,
    entries: usize,
}

fn directory(root: &File, path: &Path) -> io::Result<File> {
    let mut dir = root.try_clone()?;
    for part in path.components() {
        let Component::Normal(name) = part else {
            return Err(io::ErrorKind::PermissionDenied.into());
        };
        dir = at::open_dir_nofollow(&dir, name.as_ref())?;
    }
    Ok(dir)
}

impl Checkout {
    pub fn open(path: PathBuf) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let root = at::open_ambient_dir(&path, cap_primitives::ambient_authority())?;
        Ok(Self {
            root: Arc::new(root),
            path,
        })
    }

    /// Never follow a location supplied by the database.
    pub fn matches(&self, stored: &Path) -> bool {
        if stored != self.path {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            matches!((self.root.metadata(),self.path.metadata()),(Ok(a),Ok(b)) if (a.dev(),a.ino())==(b.dev(),b.ino()))
        }
        #[cfg(not(unix))]
        {
            true
        }
    }

    pub fn sources(&self) -> Sources {
        let mut out = Sources::default();
        let project = match directory(&self.root, Path::new(BRUK_CONFIG_DIR)) {
            Ok(dir) => dir,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    out.issues.insert("Unavailable project definitions.");
                }
                return out;
            }
        };
        let manifest = match out.file(&project, Path::new(BRUK_MANIFEST_FILE)) {
            Ok(text) => serde_saphyr::from_str::<BrukManifest>(&text).ok(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Some(BrukManifest::default()),
            Err(_) => None,
        };
        if let Some(m) = manifest {
            if m.modules.len() > 16 {
                out.issues
                    .insert("Only the first 16 definition packs were checked.");
            }
            for pack in m.modules.iter().take(16) {
                let ModuleSource::Path { path } = &pack.source;
                let path = Path::new(path.trim());
                let relative = path.strip_prefix(&self.path).unwrap_or(path);
                if validate_identifier(&pack.name).is_ok()
                    && !matches!(pack.name.as_str(), "project" | "builtin")
                    && !relative.as_os_str().is_empty()
                    && let Ok(dir) = directory(&self.root, relative)
                {
                    out.layer(&dir, Some(pack.name.clone()));
                } else {
                    out.issues
                        .insert("Skipped an unsafe or unavailable definition pack.");
                }
            }
            out.manifest = m;
        } else {
            out.issues.insert("Invalid or unreadable bruk.yaml.");
        }
        out.layer(&project, None);
        out
    }
}

impl Sources {
    fn file(&mut self, dir: &File, name: &Path) -> io::Result<String> {
        let mut options = at::OpenOptions::new();
        options
            .read(true)
            ._cap_fs_ext_follow(at::FollowSymlinks::No);
        #[cfg(unix)]
        at::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
        let file = at::open(dir, name, &options)?;
        let metadata = file.metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() != 1 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        let max = (2 * 1024 * 1024usize).saturating_sub(self.bytes).min(65536);
        if !metadata.is_file() || metadata.len() > max as u64 || max == 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        file.take(max as u64 + 1).read_to_end(&mut bytes)?;
        self.bytes += bytes.len();
        if bytes.len() > max {
            return Err(io::ErrorKind::InvalidData.into());
        }
        String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData.into())
    }

    fn layer(&mut self, dir: &File, pack: Option<String>) {
        for (folder, composite) in [("workflows", false), ("composites", true)] {
            let directory = match directory(dir, Path::new(folder)) {
                Ok(d) => d,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => {
                    self.issues.insert("Unavailable definition folder.");
                    continue;
                }
            };
            let Ok(items) = at::read_base_dir(&directory) else {
                self.issues.insert("Unreadable definition folder.");
                continue;
            };
            let mut names = vec![];
            for item in items {
                self.entries += 1;
                if self.entries > 512 {
                    self.issues.insert("Directory entry limit exceeded.");
                    return;
                }
                if let Ok(entry) = item {
                    let file = PathBuf::from(entry.file_name());
                    if matches!(
                        file.extension().and_then(|s| s.to_str()),
                        Some("yaml" | "yml")
                    ) {
                        names.push(file);
                    }
                } else {
                    self.issues.insert("Unreadable directory entry.");
                }
            }
            names.sort();
            for file in names {
                match self.file(&directory, &file) {
                    Ok(yaml) => self.charts.push(Chart {
                        pack: pack.clone(),
                        composite,
                        file,
                        yaml,
                    }),
                    Err(_) => {
                        self.issues
                            .insert("Skipped unsafe, oversized or unreadable chart.");
                    }
                }
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn pinned_and_bounded() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let dir = root.join(BRUK_CONFIG_DIR);
        let charts = dir.join("workflows");
        fs::create_dir_all(&charts).unwrap();
        fs::write(
            dir.join("bruk.yaml"),
            "modules: [{name: escape, source: {path: '../outside'}}]",
        )
        .unwrap();
        fs::write(charts.join("large.yml"), vec![0; 65537]).unwrap();
        fs::write(charts.join("ok.yaml"), "id: ok").unwrap();
        std::os::unix::fs::symlink(charts.join("ok.yaml"), charts.join("link.yaml")).unwrap();
        std::os::unix::fs::symlink(tmp.path(), dir.join("composites")).unwrap();
        let checkout = Checkout::open(root.clone()).unwrap();
        assert!(checkout.matches(&root));
        let sources = checkout.sources();
        assert_eq!(sources.charts.len(), 1);
        assert_eq!(sources.issues.len(), 3);
        fs::rename(&root, tmp.path().join("renamed")).unwrap();
        assert!(!checkout.matches(&root));
    }
}
