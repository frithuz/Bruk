use crate::server::Help;
use factory_config::mcp::{self, ProjectMcpConfig, ProjectMcpFile, ProjectMcpState};
use factory_module_api::agent::{BRUK_MCP_SERVER, mcp_server_name_reads_as};
use factory_module_api::agent::{ToolCheck, ToolPolicy};
use factory_types::ProjectSandboxMode;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn register(help: &mut Help) {
    help.add(
        "explain_permissions",
        "Evaluate agent and step rules against proposed tool and server names. No command arguments.",
        permissions,
    );
    help.add(
        "validate_mcp_config",
        "Check MCP JSON and selection using variable names only. Omit all credentials.",
        validate,
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Draft {
    json: String,
    available_variables: Option<Vec<String>>,
    #[serde(default)]
    requested_servers: Vec<String>,
}

fn reserved(name: &str) -> bool {
    mcp_server_name_reads_as(name, BRUK_MCP_SERVER)
}

fn parse(source: &str) -> Result<ProjectMcpState, Value> {
    let (servers, invalid) = mcp::parse_mcp_json(source).map_err(|e| {
        json!({
            "valid": false,
            "error": "Expected a JSON object with an mcpServers map.",
            "line": e.line
        })
    })?;
    Ok(ProjectMcpState::Loaded(ProjectMcpConfig {
        file: ProjectMcpFile::RootMcpJson,
        servers,
        invalid,
    }))
}

fn validate(a: Draft) -> Result<Value, &'static str> {
    if a.json.len() > 65536
        || a.requested_servers.len() > 128
        || a.available_variables
            .as_ref()
            .is_some_and(|v| v.len() > 256)
    {
        return Err("Use at most 64 KiB, 128 servers and 256 variable names.");
    }
    let state = match parse(&a.json) {
        Ok(state) => state,
        Err(report) => return Ok(report),
    };
    let config = state.config().unwrap();
    if config.servers.len() + config.invalid.len() > 128 {
        return Err("Use at most 128 servers.");
    }
    let mut set = mcp::resolve_mcp_servers(&state, &a.requested_servers);
    if let Some(vars) = &a.available_variables {
        mcp::preflight_mcp_servers(&mut set, &|var| {
            vars.iter()
                .any(|s| s.eq_ignore_ascii_case(var))
                .then(|| "present".to_owned())
        });
    }
    let mut valid = set.problems.is_empty();
    let mut servers = Vec::new();
    for s in &config.servers {
        let is_reserved = reserved(&s.name);
        valid &= !is_reserved;
        let variables = s
            .env_references()
            .into_iter()
            .map(|name| {
                let fallback = s.has_fallback(&name);
                let available = a
                    .available_variables
                    .as_ref()
                    .map(|v| v.iter().any(|n| n.eq_ignore_ascii_case(&name)));
                json!({"name": name, "fallback": fallback, "available": available})
            })
            .collect::<Vec<_>>();
        servers.push(json!({
            "name": s.name,
            "kind": s.transport.kind_label(),
            "enabled": !s.disabled,
            "reserved": is_reserved,
            "selected": !is_reserved && set.server(&s.name).is_some(),
            "variables": variables
        }));
    }
    // Never forward parser messages. Even malformed values may contain credentials.
    let invalid = config
        .invalid
        .iter()
        .map(|e| {
            let safe = mcp::validate_server_name(&e.name).is_ok();
            let reason = if e.reason.contains("both 'command'") {
                "Choose either command or URL."
            } else if !safe {
                "Invalid server name."
            } else {
                "Check command, URL, args, env and headers."
            };
            json!({"name": safe.then_some(&e.name), "reason": reason})
        })
        .collect::<Vec<_>>();
    let missing = a
        .requested_servers
        .iter()
        .filter(|name| {
            mcp::validate_server_name(name).is_ok()
                && !config.servers.iter().any(|s| s.name == **name)
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "valid": valid,
        "servers": servers,
        "invalid": invalid,
        "missing": missing,
        "variable_scope": if a.available_variables.is_some() { "provided" } else { "unknown" }
    }))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Proposal {
    markdown: String,
    fallback_id: Option<String>,
    /// Step sandbox override: read_only, workspace_write or full_access.
    sandbox: Option<String>,
    #[serde(default)]
    step_mcp: Vec<String>,
    mcp_json: Option<String>,
    /// Tool names such as Read or mcp__docs__search.
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    servers: Vec<String>,
}

fn permissions(a: Proposal) -> Result<Value, &'static str> {
    if a.tools.len() + a.servers.len() > 128
        || a.step_mcp.len() > 128
        || a.tools
            .iter()
            .chain(&a.servers)
            .chain(&a.step_mcp)
            .any(|n| n.len() > 128 || mcp::validate_server_name(n).is_err())
    {
        return Err("Supply up to 128 tool and server names without arguments.");
    }
    let (draft, _) = crate::agents::parse(&a.markdown, a.fallback_id.as_deref())?;
    let agent = crate::agents::BUILTINS
        .resolve_agent_draft(&draft)
        .map_err(|_| "Cannot resolve inheritance without the base definition.")?;
    let sandbox = a
        .sandbox
        .map(|s| serde_json::from_value::<ProjectSandboxMode>(json!(s)))
        .transpose()
        .map_err(|_| "Invalid step sandbox.")?
        .or(agent.sandbox);
    let mut named = agent.mcp;
    for n in a.step_mcp {
        if !named.contains(&n) {
            named.push(n)
        }
    }
    let policy = ToolPolicy::from(&agent.tools).allowing_mcp_servers(&named);
    let state = a
        .mcp_json
        .as_deref()
        .map(parse)
        .transpose()
        .map_err(|_| "Check the supplied MCP JSON.")?;
    let mut selected = state.as_ref().map(|s| mcp::resolve_mcp_servers(s, &named));
    if sandbox == Some(ProjectSandboxMode::ReadOnly)
        && let Some(set) = &mut selected
    {
        set.keep_named_only();
    }
    let server = |name: &str| {
        if reserved(name) {
            return ("excluded", "Reserved for subagents. Rename the server.");
        }
        if policy.excludes_mcp_server(name) {
            return (
                "excluded",
                "Check tools.deny and tools.allow for this server.",
            );
        }
        if !named.is_empty() && !named.iter().any(|n| n == name) {
            return ("excluded", "Outside agent and step mcp lists.");
        }
        if named.is_empty() && sandbox == Some(ProjectSandboxMode::ReadOnly) {
            return ("excluded", "Read-only steps need an explicit mcp list.");
        }
        let Some(set) = &selected else {
            return ("unknown", "Supply the MCP configuration.");
        };
        if set.server(name).is_none() {
            let disabled = state
                .as_ref()
                .and_then(ProjectMcpState::config)
                .is_some_and(|c| c.servers.iter().any(|s| s.name == name && s.disabled));
            return (
                "excluded",
                if disabled {
                    "Disabled in mcpServers."
                } else {
                    "Missing or invalid in mcpServers."
                },
            );
        }
        if named.is_empty() && sandbox.is_none() {
            return ("unknown", "Supply the effective sandbox.");
        }
        (
            "selected",
            "Included by configuration and server policy. Runtime availability is unknown.",
        )
    };
    let servers = a
        .servers
        .iter()
        .map(|s| {
            let (decision, reason) = server(s);
            json!({"name": s, "decision": decision, "reason": reason})
        })
        .collect::<Vec<_>>();
    let tool = |name: &str| {
        let selection = name
            .strip_prefix("mcp__")
            .and_then(|s| s.split_once("__"))
            .map(|(name, _)| server(name));
        match policy.check(name, None) {
            ToolCheck::Denied(_) => ("denied", "Matched tools.deny, which takes precedence."),
            ToolCheck::NotAllowed => (
                "denied",
                "Outside tools.allow or requires a matching command.",
            ),
            ToolCheck::Allowed => match selection {
                Some(("excluded", why)) => ("denied", why),
                Some(("unknown", why)) => ("unknown", why),
                _ if sandbox == Some(ProjectSandboxMode::ReadOnly)
                    && factory_module_api::agent::EDIT_TOOLS.contains(&name) =>
                {
                    ("denied", "The sandbox is read-only.")
                }
                _ => (
                    "conditional",
                    "Tool lists permit this name. Check provider and sandbox restrictions.",
                ),
            },
        }
    };
    let tools = a
        .tools
        .iter()
        .map(|name| {
            let (decision, reason) = tool(name);
            json!({"name": name, "decision": decision, "reason": reason})
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "sandbox": sandbox,
        "servers": servers,
        "tools": tools,
        "scope": "Policy only. Provider support, command patterns, credentials and live approvals can further restrict calls."
    }))
}
