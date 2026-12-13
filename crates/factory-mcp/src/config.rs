use crate::server::Help;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn register(help: &mut Help) {
    help.add(
        "validate_mcp_config",
        "Check MCP JSON and selection using variable names only. Omit all credentials.",
        validate,
    );
}

use factory_config::mcp::{self, ProjectMcpConfig, ProjectMcpFile, ProjectMcpState};
use factory_module_api::agent::{BRUK_MCP_SERVER, mcp_server_name_reads_as};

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
    let (servers,invalid)=mcp::parse_mcp_json(source).map_err(|e|json!({"valid":false,"error":"Expected a JSON object with an mcpServers map.","line":e.line}))?;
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
                json!({"name":name,"fallback":fallback,"available":available})
            })
            .collect::<Vec<_>>();
        servers.push(json!({"name":s.name,"kind":s.transport.kind_label(),"enabled":!s.disabled,
 "reserved":is_reserved,"selected":!is_reserved&&set.server(&s.name).is_some(),"variables":variables}));
    }
    // Never forward parser messages. Even malformed values may contain credentials.
    let invalid = config
        .invalid
        .iter()
        .map(|e| {
            let safe = mcp::validate_server_name(&e.name).is_ok();
            let reason = if e.reason.contains("both 'command'") {
                "Choose command or URL, not both."
            } else if !safe {
                "Invalid server name."
            } else {
                "Check command, URL, args, env and headers."
            };
            json!({"name":safe.then_some(&e.name),"reason":reason})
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
    Ok(
        json!({"valid":valid,"servers":servers,"invalid":invalid,"missing":missing,"variable_scope":if a.available_variables.is_some(){"provided"}else{"unknown"}}),
    )
}
