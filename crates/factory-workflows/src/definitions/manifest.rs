use super::{BRUK_CONFIG_DIR, BRUK_MANIFEST_FILE, BrukManifest, CatalogError};
use serde::Deserialize;
use serde_saphyr::Spanned;
use std::{fs, io, path::Path};

impl BrukManifest {
    pub(crate) fn read(path: &Path) -> Result<(Self, Option<String>), CatalogError> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Self::default(), None)),
            Err(source) => {
                return Err(CatalogError::ReadFile {
                    path: path.into(),
                    source,
                });
            }
        };
        let manifest = if empty(&raw) {
            Self::default()
        } else {
            serde_saphyr::from_str(&raw).map_err(|err| CatalogError::YamlParse {
                path: path.display().to_string(),
                message: err.to_string(),
            })?
        };
        Ok((manifest, Some(raw)))
    }

    /// Edit the current checkout's manifest, keeping pack declarations and
    /// fields this version of Bruk doesn't know about exactly as written.
    pub fn set_builtin_workflows(root: &Path, enabled: bool) -> Result<(), CatalogError> {
        let dir = root.join(BRUK_CONFIG_DIR);
        let path = dir.join(BRUK_MANIFEST_FILE);
        let (mut manifest, raw) = Self::read(&path)?;
        manifest.builtin_workflows = enabled;
        let edited = edit(raw.as_deref().unwrap_or_default(), enabled)
            .filter(|text| serde_saphyr::from_str::<Self>(text).as_ref().ok() == Some(&manifest))
            .ok_or_else(|| CatalogError::YamlParse {
                path: path.display().to_string(),
                message: "Cannot safely edit builtin_workflows in this manifest".into(),
            })?;
        let write_error = |source| CatalogError::WriteFile {
            path: path.clone(),
            source,
        };
        // Don't recreate a missing checkout.
        fs::metadata(root).map_err(write_error)?;
        fs::create_dir_all(dir).map_err(write_error)?;
        crate::source::write_checked(&path, raw.as_deref(), &edited).map_err(write_error)
    }
}

fn empty(raw: &str) -> bool {
    raw.lines()
        .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'))
}

// Use the parser's offsets so nested keys, quoted strings, and comments
// containing the setting's name cannot be mistaken for the setting.
fn edit(raw: &str, enabled: bool) -> Option<String> {
    #[derive(Deserialize)]
    struct Settings {
        builtin_workflows: Option<Spanned<bool>>,
    }

    let field = format!("builtin_workflows: {enabled}");
    let eol = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let mut text = raw.to_owned();
    if empty(raw) {
        if !raw.is_empty() && !raw.ends_with('\n') {
            text.push_str(eol);
        }
        text.push_str(&field);
        text.push_str(eol);
    } else {
        let root: Spanned<Settings> = serde_saphyr::from_str(raw).ok()?;
        if let Some(value) = root.value.builtin_workflows {
            let span = value.referenced.span();
            let start = span.byte_offset()? as usize;
            let end = start + span.byte_len()? as usize;
            raw.get(start..end)?;
            text.replace_range(start..end, &enabled.to_string());
        } else {
            let at = root.referenced.span().byte_offset()? as usize;
            if raw.get(at..)?.starts_with('{') {
                let separator = if raw[at + 1..].trim_start().starts_with('}') {
                    ""
                } else {
                    ", "
                };
                text.insert_str(at + 1, &format!("{field}{separator}"));
            } else {
                let indent = " ".repeat(root.referenced.column() as usize - 1);
                text.insert_str(at, &format!("{field}{eol}{indent}"));
            }
        }
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn toggle_preserves_the_rest_of_the_manifest() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join(BRUK_CONFIG_DIR);
        let path = dir.join(BRUK_MANIFEST_FILE);
        let save = |enabled| BrukManifest::set_builtin_workflows(tmp.path(), enabled).unwrap();
        save(false);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "builtin_workflows: false\n"
        );
        let packs = "schema_version: 1\nmodules:\n  - name: team\n    source: {path: defs}\nextra: {builtin_workflows: true}\n";
        for (original, expected) in [
            (
                format!("# team pack\n{packs}"),
                format!("# team pack\nbuiltin_workflows: false\n{packs}"),
            ),
            (
                "---\r\n# Notes 🎉\r\nmodules: []\r\n...\r\n".into(),
                "---\r\n# Notes 🎉\r\nbuiltin_workflows: false\r\nmodules: []\r\n...\r\n".into(),
            ),
            (
                "{modules: [], custom: [1, 2]}".into(),
                "{builtin_workflows: false, modules: [], custom: [1, 2]}".into(),
            ),
            ("{}".into(), "{builtin_workflows: false}".into()),
            (
                "# blank".into(),
                "# blank\nbuiltin_workflows: false\n".into(),
            ),
            (
                "builtin_workflows: true # keep\n".into(),
                "builtin_workflows: false # keep\n".into(),
            ),
        ] {
            fs::write(&path, &original).unwrap();
            save(false);
            assert_eq!(fs::read_to_string(&path).unwrap(), expected);
            save(true);
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                expected.replacen("builtin_workflows: false", "builtin_workflows: true", 1)
            );
        }
    }

    #[test]
    fn invalid_manifests_are_never_replaced() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join(BRUK_CONFIG_DIR);
        let path = dir.join(BRUK_MANIFEST_FILE);
        fs::create_dir_all(dir).unwrap();
        for invalid in [
            "modules: [",
            "builtin_workflows: wrong",
            "modules: [{name: missing-source}]",
        ] {
            fs::write(&path, invalid).unwrap();
            assert!(BrukManifest::set_builtin_workflows(tmp.path(), false).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
        }
    }
}
