//! Check a declaration before the module is built. Diagnostics can go to an MCP client,
//! so never copy a deserializer's input, unknown fields or arbitrary metadata into them.
use factory_module_api::{
    API_VERSION, ManifestError, ThemeId,
    themes::{Rgb, ThemeColors, ThemeContribution},
};
use factory_module_protocol::PROTOCOL;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{MAX_MANIFEST_BYTES, PackageFile, check_metadata};

/// Accept module.json, its manifest, a themes block or one theme. Fill in only the
/// missing outer layers of a fragment so every form uses the host's protocol decoder.
pub fn parse_theme_config(source: &[u8]) -> Result<Vec<ThemeContribution>, String> {
    if source.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("Theme JSON exceeds 8 MiB.".into());
    }
    let mut draft: Value = serde_json::from_slice(source)
        .map_err(|e| format!("Invalid JSON at line {}, column {}.", e.line(), e.column()))?;
    let Some(fields) = draft.as_object() else {
        return Err("Expected a module.json or theme object.".into());
    };
    let package = ["manifest", "protocol", "entrypoint"]
        .iter()
        .any(|k| fields.contains_key(*k));
    if !package {
        if !fields.contains_key("contributions") && !fields.contains_key("api_version") {
            let themes = if fields.len() == 1 && fields.contains_key("themes") {
                draft["themes"].take()
            } else {
                Value::Array(vec![draft])
            };
            draft = json!({
                "id":"draft", "name":"Draft", "version":"1", "api_version":API_VERSION,
                "contributions":{"themes":themes}
            });
        }
        draft = json!({"entrypoint":"draft", "protocol":PROTOCOL, "manifest":draft});
    }

    let themes = draft
        .pointer("/manifest/contributions/themes")
        .and_then(Value::as_array)
        .filter(|list| !list.is_empty())
        .ok_or("Expected at least one theme in manifest.contributions.themes.")?;
    // Serde can read structs from positional arrays. The published schema requires
    // named version components, just as the protocol requires named palette fields.
    for (path, version) in [
        ("protocol", &draft["protocol"]),
        ("manifest.api_version", &draft["manifest"]["api_version"]),
    ] {
        if !version.is_object() {
            return Err(format!(
                "{path} must be an object with major and minor numbers."
            ));
        }
    }
    // Decode complete packages from the original bytes. Going through Value
    // would hide repeated top-level fields such as a second entrypoint.
    let PackageFile { hello, entrypoint } = if package {
        serde_json::from_slice(source)
    } else {
        PackageFile::deserialize(&draft)
    }
    .map_err(|_| describe_error(themes))?;
    check_metadata(&hello, &entrypoint)?;
    hello.manifest.validate().map_err(|error| match error {
        ManifestError::InvalidTheme { theme, reason, .. } => format!("Theme `{theme}` {reason}."),
        _ => "Invalid module manifest. Check the module name, version, capabilities and contributions.".into(),
    })?;
    Ok(hello.manifest.contributions.themes)
}

// Only on decode failure, locate the offending field using the same ID and color types.
fn describe_error(themes: &[Value]) -> String {
    for (index, theme) in themes.iter().enumerate() {
        let path = format!("themes[{index}]");
        if !theme.is_object() {
            return format!("{path} must be an object.");
        }
        if ThemeId::deserialize(&theme["id"]).is_err() {
            return format!(
                "{path}.id needs 1–64 lowercase letters, digits, dots, hyphens or underscores, starting with a letter or digit."
            );
        }
        if !theme["title"].is_string() {
            return format!("{path}.title must be a string.");
        }
        for mode in ["light", "dark"] {
            let palette = &theme[mode];
            if !palette.is_object() {
                return format!("{path}.{mode} must be a palette object.");
            }
            if ThemeColors::deserialize(palette).is_err() {
                for key in ["background", "surface", "sidebar", "foreground", "accent"] {
                    if key == "accent" && palette[key].is_null() {
                        continue;
                    }
                    if Rgb::deserialize(&palette[key]).is_err() {
                        return format!("{path}.{mode}.{key} needs a #RRGGBB color.");
                    }
                }
                return format!(
                    "{path}.{mode} has an unknown field. Use background, surface, sidebar, foreground and optional accent."
                );
            }
        }
        if ThemeContribution::deserialize(theme).is_err() {
            return format!("{path} has an unknown field. Use id, title, light and dark.");
        }
    }
    "Invalid module.json. Check entrypoint, protocol and the module manifest.".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const STUDIO: &[u8] = include_bytes!("../../../../examples/native-module/themes/module.json");

    #[test]
    fn drafts_and_the_complete_package_use_the_same_declarations() {
        let draft: Value = serde_json::from_slice(STUDIO).unwrap();
        let themes = parse_theme_config(STUDIO).unwrap();
        assert_eq!(themes.len(), 2);
        let manifest = &draft["manifest"];
        for source in [manifest, &manifest["contributions"]] {
            assert_eq!(
                parse_theme_config(source.to_string().as_bytes()).unwrap(),
                themes
            );
        }
        let paper = &manifest["contributions"]["themes"][0];
        assert_eq!(
            parse_theme_config(paper.to_string().as_bytes()).unwrap(),
            themes[..1]
        );
    }

    #[test]
    fn a_valid_theme_cannot_hide_an_invalid_enclosing_declaration() {
        let draft: Value = serde_json::from_slice(STUDIO).unwrap();
        for (path, value, reason) in [
            ("/entrypoint", json!("../run"), "entrypoint"),
            ("/protocol", json!([1, 0]), "protocol"),
            ("/protocol/major", json!(2), "protocol"),
            ("/manifest/api_version", json!([0, 10]), "api_version"),
            ("/manifest/api_version/minor", json!(9), "0.10"),
            ("/manifest/api_version/minor", json!(65535), "API"),
            ("/manifest/contributions/themes", json!([]), "at least one"),
            (
                "/manifest/contributions/themes/1/id",
                json!("paper"),
                "more than once",
            ),
            (
                "/manifest/contributions/themes/1/id",
                json!("Bad Id"),
                "themes[1].id",
            ),
            (
                "/manifest/contributions/themes/0/title",
                json!(" "),
                "title",
            ),
            (
                "/manifest/contributions/themes/0/title",
                json!("line\nbreak"),
                "title",
            ),
            (
                "/manifest/contributions/themes/0/title",
                json!("x".repeat(81)),
                "title",
            ),
            ("/manifest/contributions/themes/0", json!([]), "themes[0]"),
            (
                "/manifest/contributions/themes/1/dark",
                json!(vec!["#000000"; 4]),
                "dark",
            ),
            (
                "/manifest/contributions/themes/1/light/accent",
                json!("#abc"),
                "light.accent",
            ),
        ] {
            let mut invalid = draft.clone();
            *invalid.pointer_mut(path).unwrap() = value;
            let error = parse_theme_config(invalid.to_string().as_bytes()).unwrap_err();
            assert!(error.contains(reason), "{path}: {error}");
        }
    }

    #[test]
    fn invalid_inputs_report_a_location_without_echoing_arbitrary_data() {
        assert!(parse_theme_config(b"{\n!").unwrap_err().contains("line 2"));
        let repeated =
            String::from_utf8_lossy(STUDIO).replacen('{', r#"{"entrypoint":"PRIVATE","#, 1);
        assert!(
            !parse_theme_config(repeated.as_bytes())
                .unwrap_err()
                .contains("PRIVATE")
        );
        let mut draft: Value = serde_json::from_slice(STUDIO).unwrap();
        let theme = &mut draft["manifest"]["contributions"]["themes"][0];
        theme["dark"]["PRIVATE"] = json!("PRIVATE");
        let error = parse_theme_config(theme.to_string().as_bytes()).unwrap_err();
        assert!(error.contains("dark") && !error.contains("PRIVATE"));
        theme["light"].as_object_mut().unwrap().remove("sidebar");
        let error = parse_theme_config(theme.to_string().as_bytes()).unwrap_err();
        assert!(error.contains("light.sidebar"));
    }
}
