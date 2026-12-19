//! Short-lived settings client. Only initialize and list tools, never invoke one.
//! Treat all replies as untrusted, including errors and tool annotations.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    time::{Duration, Instant},
};

use factory_config::mcp::valid_tool_name;
use factory_module_api::{CancelToken, agent::McpServerTransport, services::ProcessSpec};
use factory_types::ChildCommand;
use serde_json::{Value, json};
use ureq::http::{Response, Uri};

use crate::{
    http::UreqTransport,
    process::{child_environment, host_var},
};

const TIMEOUT: Duration = Duration::from_secs(20);
const LIMIT: u64 = 8 * 1024 * 1024;
const BAD_RESPONSE: &str = "The server didn't return a valid MCP response.";
const STOPPED: &str = "The server closed the connection or returned too much data.";
const TIMED_OUT: &str = "The server took too long to list its tools.";
const CANCELLED: &str = "Tool discovery cancelled.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedTool {
    pub name: String,
    /// A suggestion for the review UI. This grants no permission.
    pub read_only_hint: Option<bool>,
}

type Result<T> = std::result::Result<T, &'static str>;

/// Call on a worker, after the user explicitly asks to start this exact server.
/// Only pass the variables configured for the server, never the agent's whole environment.
pub fn list_tools(
    transport: &McpServerTransport,
    dir: &Path,
    path: Option<String>,
    cancel: &CancelToken,
) -> Result<Vec<ListedTool>> {
    if cancel.is_cancelled() {
        return Err(CANCELLED);
    }
    match transport {
        McpServerTransport::Stdio { command, args, env } => {
            let mut spec = ProcessSpec::new(command);
            if let Some(path) = path {
                spec.env.insert("PATH".into(), path);
            }
            spec.env.extend(env.clone());
            let mut child = ChildCommand::new(command)
                .args(args)
                .env_clear()
                .envs(child_environment(&spec, None, &host_var))
                .current_dir(dir)
                .new_session()
                .timeout(TIMEOUT)
                .spawn_piped()
                .map_err(
                    |_| "Couldn't start the server. Check its command and the project folder.",
                )?;
            let stop = child.terminator();
            let _guard = cancel.on_cancel(move || stop.terminate());
            let mut stdin = child.stdin.take().ok_or(STOPPED)?;
            let mut stdout = BufReader::new(child.stdout.take().ok_or(STOPPED)?.take(LIMIT));
            let mut stderr = child.stderr.take().ok_or(STOPPED)?;
            // Drain diagnostics without displaying or logging credential-bearing output.
            std::thread::Builder::new()
                .name("mcp-list-stderr".into())
                .spawn(move || {
                    let _ = io::copy(&mut stderr, &mut io::sink());
                })
                .map_err(|_| STOPPED)?;
            let result = discover(cancel, |message, _| {
                writeln!(stdin, "{message}").map_err(|_| STOPPED)?;
                if message.get("id").is_none() {
                    return Ok(Value::Null);
                }
                let mut line = String::new();
                loop {
                    line.clear();
                    if stdout.read_line(&mut line).map_err(|_| STOPPED)? == 0 {
                        return Err(STOPPED);
                    }
                    if line.trim().is_empty() {
                        continue;
                    }
                    let reply: Value = serde_json::from_str(&line).map_err(|_| BAD_RESPONSE)?;
                    if reply.get("method").is_none() && reply["id"] == message["id"] {
                        return Ok(reply);
                    }
                }
            });
            drop(stdin);
            child.terminate();
            if child.timed_out() {
                Err(TIMED_OUT)
            } else {
                result
            }
        }
        McpServerTransport::Http { url, headers } | McpServerTransport::Sse { url, headers } => {
            remote(
                url,
                headers,
                matches!(transport, McpServerTransport::Sse { .. }),
                cancel,
            )
        }
        _ => Err("This server transport doesn't support tool discovery."),
    }
}

fn discover(
    cancel: &CancelToken,
    mut exchange: impl FnMut(Value, Option<&str>) -> Result<Value>,
) -> Result<Vec<ListedTool>> {
    let init = exchange(
        json!({
            "jsonrpc":"2.0", "id":1, "method":"initialize",
            "params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"Bruk","version":env!("CARGO_PKG_VERSION")}}
        }),
        None,
    )?;
    let version = result(&init, 1)?
        .get("protocolVersion")
        .and_then(Value::as_str)
        .ok_or(BAD_RESPONSE)?;
    if !matches!(
        version,
        "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25"
    ) {
        return Err("This server uses an unsupported MCP version.");
    }
    exchange(
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        Some(version),
    )?;
    let mut params = json!({});
    let mut cursors = BTreeSet::new();
    let mut tools = BTreeMap::new();
    for id in 2..=65 {
        if cancel.is_cancelled() {
            return Err(CANCELLED);
        }
        let page = exchange(
            json!({"jsonrpc":"2.0","id":id,"method":"tools/list","params":params}),
            Some(version),
        )?;
        let page = result(&page, id)?;
        for tool in page["tools"].as_array().ok_or(BAD_RESPONSE)? {
            let name = tool["name"]
                .as_str()
                .filter(|name| name.len() <= 256 && valid_tool_name(name))
                .ok_or("The server returned an invalid tool name.")?;
            let hint = tool
                .pointer("/annotations/readOnlyHint")
                .and_then(Value::as_bool);
            if tools.insert(name.to_owned(), hint).is_some() {
                return Err("The server listed a tool more than once.");
            }
            if tools.len() > 2048 {
                return Err("The server listed too many tools to review.");
            }
        }
        match &page["nextCursor"] {
            Value::Null => {
                return Ok(tools
                    .into_iter()
                    .map(|(name, read_only_hint)| ListedTool {
                        name,
                        read_only_hint,
                    })
                    .collect());
            }
            Value::String(cursor) if cursor.len() <= 8192 && cursors.insert(cursor.clone()) => {
                params = json!({"cursor":cursor})
            }
            _ => return Err(BAD_RESPONSE),
        }
    }
    Err("The server returned too many pages of tools.")
}

fn result(reply: &Value, id: u64) -> Result<&Value> {
    if reply["jsonrpc"] != "2.0" || reply["id"] != id {
        return Err(BAD_RESPONSE);
    }
    if reply.get("error").is_some() {
        return Err("The server rejected tool discovery. Check its settings and credentials.");
    }
    reply.get("result").ok_or(BAD_RESPONSE)
}

fn check(
    response: std::result::Result<Response<ureq::Body>, ureq::Error>,
) -> Result<Response<ureq::Body>> {
    let response = response.map_err(|e| match e {
        ureq::Error::Timeout(_) => TIMED_OUT,
        _ => "Couldn't connect to the MCP server. Check its URL and your connection.",
    })?;
    match response.status().as_u16() {
        200..=299 => Ok(response),
        401 | 403 => Err(
            "The server denied access. Check its credentials in Project Settings › Environment.",
        ),
        300..=399 => Err("The server redirected the request. Use its final URL in the MCP file."),
        _ => Err("The MCP server couldn't list tools. Check the URL and transport."),
    }
}

// Keep credentials on the reviewed origin when an older SSE server announces its POST endpoint.
fn endpoint(base: &str, target: &str) -> Result<String> {
    let original: Uri = base.parse().map_err(|_| BAD_RESPONSE)?;
    let url = if target.starts_with('/') && !target.starts_with("//") {
        format!(
            "{}://{}{}",
            original.scheme_str().ok_or(BAD_RESPONSE)?,
            original.authority().ok_or(BAD_RESPONSE)?,
            target
        )
    } else {
        target.to_owned()
    };
    let parsed: Uri = url.parse().map_err(|_| BAD_RESPONSE)?;
    if parsed.authority() != original.authority() || parsed.scheme() != original.scheme() {
        return Err("The server requested a different address for sending credentials.");
    }
    Ok(url)
}

fn remote(
    url: &str,
    headers: &BTreeMap<String, String>,
    legacy: bool,
    cancel: &CancelToken,
) -> Result<Vec<ListedTool>> {
    let deadline = Instant::now() + TIMEOUT;
    let remaining = || {
        if cancel.is_cancelled() {
            return Err(CANCELLED);
        }
        deadline
            .checked_duration_since(Instant::now())
            .ok_or(TIMED_OUT)
    };
    let agent = UreqTransport::agent();
    let mut post = url.to_owned();
    let mut stream = None;
    if legacy {
        let mut get = agent.get(url).header("Accept", "text/event-stream");
        for (key, value) in headers {
            get = get.header(key, value);
        }
        let response = check(
            get.config()
                .timeout_global(Some(remaining()?))
                .build()
                .call(),
        )?;
        let mut input = BufReader::new(response.into_body().into_reader().take(LIMIT));
        let (event, data) = event(&mut input)?;
        if event != "endpoint" {
            return Err(BAD_RESPONSE);
        }
        post = endpoint(url, &data)?;
        stream = Some(input);
    }
    let mut session: Option<ureq::http::HeaderValue> = None;
    let mut budget = LIMIT;
    discover(cancel, |message, version| {
        let mut request = agent
            .post(&post)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        for (key, value) in headers {
            request = request.header(key, value);
        }
        if let Some(id) = &session {
            request = request.header("Mcp-Session-Id", id);
        }
        if let Some(version) = version {
            request = request.header("MCP-Protocol-Version", version);
        }
        let response = check(
            request
                .config()
                .timeout_global(Some(remaining()?))
                .build()
                .send(message.to_string()),
        )?;
        if version.is_none() {
            session = response.headers().get("Mcp-Session-Id").cloned();
        }
        if message.get("id").is_none() {
            return Ok(Value::Null);
        }
        if let Some(input) = &mut stream {
            return sse_reply(input, &message["id"]);
        }
        let sse = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let mut input = BufReader::new(response.into_body().into_reader().take(budget));
        let reply = if sse {
            sse_reply(&mut input, &message["id"])?
        } else {
            serde_json::from_reader(&mut input).map_err(|_| BAD_RESPONSE)?
        };
        budget = input.get_ref().limit();
        if budget == 0 {
            return Err(STOPPED);
        }
        Ok(reply)
    })
}

fn sse_reply(input: &mut impl BufRead, id: &Value) -> Result<Value> {
    loop {
        let (_, data) = event(input)?;
        let message: Value = serde_json::from_str(&data).map_err(|_| BAD_RESPONSE)?;
        if message.get("method").is_none() && message["id"] == *id {
            return Ok(message);
        }
    }
}

fn event(input: &mut impl BufRead) -> Result<(String, String)> {
    let mut event = String::new();
    let mut data = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line).map_err(|_| STOPPED)? == 0 {
            return Err(STOPPED);
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            if !data.is_empty() {
                return Ok((event, data));
            }
            event.clear();
        } else if let Some(value) = line.strip_prefix("event:") {
            event = value.trim().to_owned();
        } else if let Some(value) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
        }
    }
}

#[cfg(test)]
mod tests;
