//! What Bruk sends: prompt content and MCP servers, in ACP's shapes.

use std::path::Path;

use base64::Engine as _;
use factory_module_api::agent::{
    AgentError, McpServerConfig, McpServerTransport, PromptContent, PromptRequest,
};
use serde_json::{Value, json};

use super::AgentInfo;

/// The largest image or audio file sent inline.
pub(crate) const MAX_INLINE_BYTES: u64 = 20 * 1024 * 1024;

/// A `file://` URI for `path`, percent-encoding what isn't a plain path character.
pub fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn resource_link(path: &Path, mime_type: Option<&str>) -> Value {
    let mut link = json!({
        "type": "resource_link",
        "uri": file_uri(path),
        "name": file_name(path),
    });
    if let Some(mime_type) = mime_type {
        link["mimeType"] = Value::String(mime_type.to_owned());
    }
    link
}

fn inline(path: &Path) -> Result<String, AgentError> {
    let size = std::fs::metadata(path)
        .map_err(|err| AgentError::other(format!("couldn't read {}: {err}", path.display())))?
        .len();
    if size > MAX_INLINE_BYTES {
        return Err(AgentError::other(format!(
            "{} is {} MB, more than the {} MB that can be attached",
            path.display(),
            size / (1024 * 1024),
            MAX_INLINE_BYTES / (1024 * 1024)
        )));
    }
    let bytes = std::fs::read(path)
        .map_err(|err| AgentError::other(format!("couldn't read {}: {err}", path.display())))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// The prompt's content blocks, and warnings for what had to be sent another way because the
/// agent can't take it (an image to an agent without image prompts goes as a link).
pub(crate) fn prompt_blocks(
    request: &PromptRequest,
    agent: &AgentInfo,
) -> Result<(Vec<Value>, Vec<String>), AgentError> {
    let mut blocks = Vec::new();
    let mut warnings = Vec::new();
    for content in &request.content {
        match content {
            PromptContent::Text { text } => blocks.push(json!({ "type": "text", "text": text })),
            PromptContent::Image { path, mime_type } => {
                if agent.prompt_images {
                    let mut block = json!({
                        "type": "image",
                        "data": inline(path)?,
                        "mimeType": mime_type,
                    });
                    block["uri"] = Value::String(file_uri(path));
                    blocks.push(block);
                } else {
                    warnings.push(format!(
                        "The agent can't take images, so {} was sent as a link.",
                        file_name(path)
                    ));
                    blocks.push(resource_link(path, Some(mime_type)));
                }
            }
            PromptContent::Audio { path, mime_type } => {
                if agent.prompt_audio {
                    blocks.push(json!({
                        "type": "audio",
                        "data": inline(path)?,
                        "mimeType": mime_type,
                    }));
                } else {
                    warnings.push(format!(
                        "The agent can't take audio, so {} was sent as a link.",
                        file_name(path)
                    ));
                    blocks.push(resource_link(path, Some(mime_type)));
                }
            }
            PromptContent::File { path, mime_type } => {
                blocks.push(resource_link(path, mime_type.as_deref()));
            }
            PromptContent::EmbeddedResource {
                uri,
                mime_type,
                text,
            } => {
                if agent.prompt_embedded_context {
                    let mut resource = json!({ "uri": uri, "text": text });
                    if let Some(mime_type) = mime_type {
                        resource["mimeType"] = Value::String(mime_type.clone());
                    }
                    blocks.push(json!({ "type": "resource", "resource": resource }));
                } else {
                    blocks.push(json!({
                        "type": "text",
                        "text": format!("{uri}:\n\n{text}"),
                    }));
                }
            }
            _ => warnings.push("Part of the prompt couldn't be sent to the agent.".to_owned()),
        }
    }
    for note in &request.steering {
        blocks.push(json!({ "type": "text", "text": note }));
    }
    if blocks.is_empty() {
        return Err(AgentError::other("the prompt is empty"));
    }
    Ok((blocks, warnings))
}

fn pairs<'a>(values: impl IntoIterator<Item = (&'a String, &'a String)>) -> Vec<Value> {
    values
        .into_iter()
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect()
}

/// The session's MCP servers in ACP's shape, leaving out the ones the agent can't reach, with a
/// warning for each.
pub(crate) fn mcp_servers(
    servers: &[McpServerConfig],
    agent: &AgentInfo,
    label: &str,
) -> (Vec<Value>, Vec<String>) {
    let mut out = Vec::new();
    let mut warnings = Vec::new();
    for server in servers {
        let name = &server.name;
        match &server.transport {
            McpServerTransport::Stdio { command, args, env } => out.push(json!({
                "name": name,
                "command": command,
                "args": args,
                "env": pairs(env),
            })),
            McpServerTransport::Http { url, headers } if agent.mcp_http => out.push(json!({
                "type": "http",
                "name": name,
                "url": url,
                "headers": pairs(headers),
            })),
            McpServerTransport::Sse { url, headers } if agent.mcp_sse => out.push(json!({
                "type": "sse",
                "name": name,
                "url": url,
                "headers": pairs(headers),
            })),
            transport => warnings.push(format!(
                "{label} can't reach MCP servers over {}, so `{name}` wasn't started.",
                transport.kind_name()
            )),
        }
    }
    (out, warnings)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn agent(images: bool, embedded: bool) -> AgentInfo {
        AgentInfo {
            prompt_images: images,
            prompt_embedded_context: embedded,
            mcp_http: true,
            ..AgentInfo::default()
        }
    }

    #[test]
    fn file_uris_encode_what_paths_may_hold() {
        assert_eq!(
            file_uri(Path::new("/tmp/My Notes/a#1.md")),
            "file:///tmp/My%20Notes/a%231.md"
        );
    }

    #[test]
    fn prompts_carry_text_files_images_and_steering() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("shot.png");
        std::fs::write(&image, b"png").unwrap();
        let request = PromptRequest::text("Look")
            .with_content(PromptContent::image(&image, "image/png"))
            .with_content(PromptContent::file("/w/src/main.rs"))
            .with_content(PromptContent::EmbeddedResource {
                uri: "bruk://step/1".into(),
                mime_type: None,
                text: "notes".into(),
            })
            .with_steering("also check tests");

        let (blocks, warnings) = prompt_blocks(&request, &agent(true, true)).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(blocks[0], json!({ "type": "text", "text": "Look" }));
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["data"], "cG5n");
        assert_eq!(blocks[1]["mimeType"], "image/png");
        assert_eq!(
            blocks[2],
            json!({ "type": "resource_link", "uri": "file:///w/src/main.rs", "name": "main.rs" })
        );
        assert_eq!(
            blocks[3],
            json!({ "type": "resource", "resource": { "uri": "bruk://step/1", "text": "notes" } })
        );
        assert_eq!(
            blocks[4],
            json!({ "type": "text", "text": "also check tests" })
        );

        let (blocks, warnings) = prompt_blocks(&request, &agent(false, false)).unwrap();
        assert_eq!(warnings.len(), 1);
        assert_eq!(blocks[1]["type"], "resource_link");
        assert_eq!(blocks[3]["type"], "text");

        assert!(prompt_blocks(&PromptRequest::new(), &agent(true, true)).is_err());
    }

    #[test]
    fn mcp_servers_use_acps_shapes_and_skip_unreachable_ones() {
        let env: BTreeMap<String, String> = [("TOKEN".to_owned(), "t".to_owned())].into();
        let servers = [
            McpServerConfig::new(
                "linear",
                McpServerTransport::Stdio {
                    command: "npx".into(),
                    args: vec!["linear-mcp".into()],
                    env,
                },
            ),
            McpServerConfig::new(
                "remote",
                McpServerTransport::Http {
                    url: "https://mcp.example.com".into(),
                    headers: BTreeMap::new(),
                },
            ),
            McpServerConfig::new(
                "old",
                McpServerTransport::Sse {
                    url: "https://mcp.example.com/sse".into(),
                    headers: BTreeMap::new(),
                },
            ),
        ];
        let (out, warnings) = mcp_servers(&servers, &agent(false, false), "Codex");
        assert_eq!(
            out,
            [
                json!({ "name": "linear", "command": "npx", "args": ["linear-mcp"], "env": [{ "name": "TOKEN", "value": "t" }] }),
                json!({ "type": "http", "name": "remote", "url": "https://mcp.example.com", "headers": [] }),
            ]
        );
        assert_eq!(
            warnings,
            ["Codex can't reach MCP servers over sse, so `old` wasn't started."]
        );
    }
}
