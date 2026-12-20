//! Offline manuals for built-in and standalone modules. This never starts a module.
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    sync::LazyLock,
};

use factory_manual::{Catalog, Guide, GuidePage};
use factory_module_api::{Module, ModuleManifest};

use super::Package;

// The binary's embedded pages cannot change during a session. Read the
// manifests once even when a help client calls read_docs for each section.
type LoadedGuide = Result<Guide, (String, String)>;
static BUILTINS: LazyLock<Vec<LoadedGuide>> = LazyLock::new(|| {
    crate::builtin_modules()
        .into_iter()
        .filter_map(|module| {
            let manifest = module.manifest();
            manifest.contributions.manual.as_ref()?;
            Some(
                embedded(module.as_ref(), &manifest)
                    .map_err(|reason| (manifest.id.to_string(), reason)),
            )
        })
        .collect()
});

/// Load the same pages in Documentation and bruk-help, including inactive packages.
pub fn manual_catalog<'a>(packages: impl Iterator<Item = &'a Package>) -> Catalog {
    let installed = packages.filter_map(|package| {
        let manifest = package.manifest();
        manifest.contributions.manual.as_ref()?;
        Some(
            guide(manifest, |path| read(&package.directory, path))
                .map_err(|reason| (manifest.id.to_string(), reason)),
        )
    });
    let mut errors = Vec::new();
    let mut guides = Vec::new();
    for result in BUILTINS.iter().cloned().chain(installed) {
        match result {
            Ok(guide) => guides.push(guide),
            Err(problem) => errors.push(problem),
        }
    }
    let mut catalog = Catalog::new(guides);
    for (module, reason) in errors {
        catalog.problem(&module, reason);
    }
    catalog
}

fn embedded(module: &dyn Module, manifest: &ModuleManifest) -> Result<Guide, String> {
    guide(manifest, |path| {
        module
            .manual_markdown(path)
            .map(str::to_owned)
            .ok_or_else(|| "missing embedded Markdown".to_string())
    })
}

fn guide(
    manifest: &ModuleManifest,
    load: impl Fn(&str) -> Result<String, String>,
) -> Result<Guide, String> {
    let manual = manifest.contributions.manual.as_ref().ok_or("no manual")?;
    if let Some((_, reason)) = manual.problem() {
        return Err(reason);
    }
    let mut pages = Vec::with_capacity(manual.pages.len());
    for page in &manual.pages {
        let markdown = load(&page.path).map_err(|reason| {
            format!(
                "Cannot read manual page {} ({}): {reason}",
                page.id, page.path
            )
        })?;
        pages.push(GuidePage {
            id: page.id.clone(),
            path: page.path.clone(),
            markdown,
        });
    }
    Ok(Guide {
        module: manifest.id.to_string(),
        name: manifest.name.clone(),
        pages,
    })
}

fn read(root: &Path, path: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    open(root, path)
        .map_err(|e| e.to_string())?
        .take(factory_manual::MAX_PAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > factory_manual::MAX_PAGE_BYTES {
        return Err("pages cannot exceed 128 KiB".into());
    }
    String::from_utf8(bytes).map_err(|_| "the page isn't UTF-8 text".into())
}

// Open each component relative to the last directory descriptor. A replacement
// between checking a directory and reading its child cannot redirect the read.
#[cfg(unix)]
fn open(root: &Path, path: &str) -> io::Result<File> {
    let mut file = super::copy::open_source(rustix::fs::CWD, root)?;
    for part in path.split('/') {
        file = super::copy::open_source(&file, Path::new(part))?;
    }
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    Ok(file)
}

#[cfg(not(unix))]
fn open(root: &Path, path: &str) -> io::Result<File> {
    let mut dir = root.to_owned();
    for part in path.split('/') {
        super::check_directory(&dir)?;
        dir.push(part);
    }
    super::copy::open_regular(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::{
        ModuleId,
        manual::{ManualContribution, ManualPage},
    };

    struct Theme;

    impl Module for Theme {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("test.theme"), "Theme", "1").with_manual(
                ManualContribution::new([ManualPage::new("intro", "theme.md")]),
            )
        }
        fn manual_markdown(&self, path: &str) -> Option<&'static str> {
            (path == "theme.md").then_some("# Pick a theme\n\nSee the colourwheel.")
        }
    }

    #[test]
    fn builtins_supply_embedded_pages_before_initialization() {
        let catalog = Catalog::new([embedded(&Theme, &Theme.manifest()).unwrap()]);
        let hit = &catalog.search("colourwheel", 1)[0];
        assert_eq!(hit.page.uri, "bruk://module-manual/test.theme/intro");
    }

    #[cfg(unix)]
    #[test]
    fn guide_files_and_parent_directories_cannot_be_aliases() {
        use std::{fs, os::unix::fs::symlink};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("package");
        fs::create_dir(&root).unwrap();
        fs::write(dir.path().join("outside.md"), "# Secret").unwrap();
        symlink("..", root.join("docs")).unwrap();
        symlink("../outside.md", root.join("guide.md")).unwrap();
        assert!(read(&root, "docs/outside.md").is_err());
        assert!(read(&root, "guide.md").is_err());
    }
}
