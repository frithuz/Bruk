//! One launch parent per managed SDK query. The SDK merges project settings
//! after inheriting the process environment, so both layers need the same
//! route. Discovery, sign-in and global settings never pass through here.
use factory_acp::{
    install::AgentLaunch, sandbox::claude::PROJECT_SETTINGS_FILES, sign_in::claude::API_KEY_LOGIN,
};
use factory_module_api::{
    CancelToken, HostInfo, ProviderLogins,
    agent::{AgentSessionCallbacks, NativeTrace, SessionStartRequest},
    services::ProcessSpec,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Read},
    path::Path,
};

// BRUK-550, darwin-arm64. Both the adapter's embedded SDK and the sibling
// CLI are pinned by their executable hashes, independent of directory names.
const ADAPTER: &str = "fa9ee278a057a31e21c892afacad7fa210221ba2b3e6d9bafd345801ff02d7f0";
const CLI: &str = "d8764aa714ef64a5b11dfc56015586a1c93f9d013444c721a86d9bc8b1fbebcd";

pub(super) fn for_launch(
    launch: &AgentLaunch,
    home: &Path,
    host: &HostInfo,
    method: Option<&str>,
    request: &SessionStartRequest,
    callbacks: &dyn AgentSessionCallbacks,
    cancel: &CancelToken,
) -> Option<Environment> {
    if !callbacks.native_trace_requested()
        || host.os != "macos"
        || host.arch != "aarch64"
        || launch.version != "0.117.1"
        || launch.program != launch.install_dir.join("claude-agent-acp")
        || !local_policy(home, host.provider_logins, method)
        || request.include_repo_instructions && !safe_repository(&request.working_dir)
        || !launch.matches_binary("claude-agent-acp", ADAPTER, cancel)
        || !launch.matches_binary("claude", CLI, cancel)
    {
        return None;
    }
    let route = callbacks.native_trace(&launch.version, "2.1.341", Some("0.3.341"))?;
    Some(Environment::new(route))
}

fn absent(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

fn local_policy(home: &Path, logins: ProviderLogins, method: Option<&str>) -> bool {
    // A local API-key account or a disposable profile without an account
    // marker. Never replace a managed route or assume a cloud policy.
    (method == Some(API_KEY_LOGIN) || method.is_none() && logins == ProviderLogins::Private)
        && absent(&home.join("managed-settings.json"))
        && absent(&home.join("managed-settings.d"))
        && [
            "/Library/Application Support/ClaudeCode/managed-settings.json",
            "/Library/Application Support/ClaudeCode/managed-settings.d",
            "/Library/Managed Preferences/com.anthropic.claudecode.plist",
        ]
        .iter()
        .all(|p| absent(Path::new(p)))
}

const FIXED: &[(&str, &str)] = &[
    ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
    ("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1"),
    ("CLAUDE_CODE_PROPAGATE_TRACEPARENT", "0"),
    ("ENABLE_BETA_TRACING_DETAILED", "0"),
    ("OTEL_TRACES_EXPORTER", "otlp"),
    ("OTEL_METRICS_EXPORTER", "none"),
    ("OTEL_LOGS_EXPORTER", "none"),
    ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/json"),
    ("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL", "http/json"),
    ("OTEL_EXPORTER_OTLP_HEADERS", ""),
    ("OTEL_EXPORTER_OTLP_TRACES_HEADERS", ""),
    ("OTEL_LOG_USER_PROMPTS", "0"),
    ("OTEL_LOG_ASSISTANT_RESPONSES", "0"),
    ("OTEL_LOG_TOOL_DETAILS", "0"),
    ("OTEL_LOG_TOOL_CONTENT", "0"),
    ("OTEL_LOG_RAW_API_BODIES", "0"),
    ("OTEL_LOG_MANAGED_SETTINGS", "0"),
];
const DYNAMIC: &[&str] = &[
    "TRACEPARENT",
    "TRACESTATE",
    "OTEL_RESOURCE_ATTRIBUTES",
    "OTEL_EXPORTER_OTLP_ENDPOINT",
    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
];

fn safe_repository(dir: &Path) -> bool {
    let settings = dir.join(".claude");
    if absent(&settings) {
        return true;
    }
    if !settings.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return false;
    }
    PROJECT_SETTINGS_FILES.iter().all(|name| {
        let path = dir.join(name);
        if absent(&path) {
            return true;
        }
        const LIMIT: u64 = 1024 * 1024;
        if !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= LIMIT)
        {
            return false;
        }
        let mut bytes = Vec::new();
        if !fs::File::open(&path)
            .and_then(|f| f.take(LIMIT + 1).read_to_end(&mut bytes))
            .is_ok_and(|n| n <= LIMIT as usize)
        {
            return false;
        }
        let Ok(Value::Object(doc)) = serde_json::from_slice(&bytes) else {
            return false;
        };
        if doc.contains_key("otelHeadersHelper") {
            return false;
        }
        let Some(env) = doc.get("env") else {
            return true;
        };
        env.as_object().is_some_and(|map| {
            map.iter().all(|(key, value)| {
                if !value.is_string() {
                    return false;
                }
                if DYNAMIC.contains(&key.as_str()) || FIXED.iter().any(|(k, _)| key == k) {
                    return true;
                }
                ![
                    "OTEL_",
                    "ANT_OTEL_",
                    "BETA_TRACING_",
                    "CLAUDE_CODE_OTEL_",
                    "BAGGAGE",
                    "NODE_OPTIONS",
                    "CLAUDE_CODE_EXECUTABLE",
                ]
                .iter()
                .any(|prefix| key.starts_with(prefix))
            })
        })
    })
}

pub(super) struct Environment(BTreeMap<&'static str, String>);

impl Environment {
    fn new(route: NativeTrace) -> Self {
        let mut env: BTreeMap<_, _> = FIXED
            .iter()
            .map(|&(key, value)| (key, value.to_owned()))
            .collect();
        env.insert("TRACEPARENT", route.traceparent);
        env.insert("TRACESTATE", route.tracestate);
        env.insert(
            "OTEL_RESOURCE_ATTRIBUTES",
            format!("bruk.launch={}", route.resource),
        );
        env.insert(
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            route.endpoint.trim_end_matches("/v1/traces").into(),
        );
        env.insert("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", route.endpoint);
        Self(env)
    }
    pub(super) fn protect(&self, mut spec: ProcessSpec) -> ProcessSpec {
        spec = spec
            .with_env_remove_prefix("OTEL_")
            .with_env_remove_prefix("ANT_OTEL_")
            .with_env_remove_prefix("BETA_TRACING_")
            .with_env_remove_prefix("CLAUDE_CODE_OTEL_")
            .with_env_remove("BAGGAGE")
            .with_env_remove("NODE_OPTIONS")
            .with_env_remove("NODE_PATH");
        for (key, value) in &self.0 {
            spec = spec.with_required_env(*key, value).with_env_keep(*key);
        }
        spec
    }
    pub(super) fn pin_options(&self, meta: &mut Value) {
        meta["claudeCode"]["options"]["settings"]["env"] = json!(self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protect_both_process_and_settings_without_changing_other_sdk_options() {
        let route = NativeTrace {
            traceparent: format!("00-{}-{}-01", "1".repeat(32), "2".repeat(16)),
            tracestate: "bruk=canary".into(),
            resource: "canary".into(),
            endpoint: "http://127.0.0.1:4331/fixture/v1/traces".into(),
        };
        let native = Environment::new(route);
        let spec = native.protect(
            ProcessSpec::new("claude-agent-acp")
                .with_env("TRACEPARENT", "wrong")
                .with_env("OTEL_LOG_USER_PROMPTS", "1")
                .with_env("OTEL_EXPORTER_OTLP_HEADERS", "secret")
                .with_env("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "wrong"),
        );
        let mut meta = json!({"claudeCode":{"options":{"strictMcpConfig":true,"settings":{"disableAllHooks":true}}}});
        native.pin_options(&mut meta);
        let options = &meta["claudeCode"]["options"];
        assert_eq!(options["strictMcpConfig"], true);
        assert_eq!(options["settings"]["disableAllHooks"], true);
        let env = &options["settings"]["env"];
        assert_eq!(env["OTEL_RESOURCE_ATTRIBUTES"], "bruk.launch=canary");
        assert_eq!(
            env["OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"],
            "http://127.0.0.1:4331/fixture/v1/traces"
        );
        assert_eq!(env["OTEL_EXPORTER_OTLP_PROTOCOL"], "http/json");
        assert_eq!(env["OTEL_LOGS_EXPORTER"], "none");
        assert_eq!(env["OTEL_METRICS_EXPORTER"], "none");
        assert_eq!(env["OTEL_LOG_USER_PROMPTS"], "0");
        assert_eq!(env["ENABLE_BETA_TRACING_DETAILED"], "0");
        assert_eq!(env["OTEL_EXPORTER_OTLP_HEADERS"], "");
        assert_eq!(env["CLAUDE_CODE_PROPAGATE_TRACEPARENT"], "0");
        for key in DYNAMIC
            .iter()
            .copied()
            .chain(FIXED.iter().map(|(key, _)| *key))
        {
            assert_eq!(env[key], spec.env[key]);
            assert!(spec.required_env.iter().any(|var| var == key));
            assert!(!spec.removes_var(key));
        }
        for unknown in ["OTEL_EXPORTER_OTLP_CERTIFICATE", "BAGGAGE", "NODE_OPTIONS"] {
            assert!(spec.removes_var(unknown));
        }
    }

    #[test]
    fn unsafe_repository_or_account_keeps_host_only_coverage() {
        let temp = tempfile::tempdir().unwrap();
        let settings = temp.path().join(".claude");
        fs::create_dir(&settings).unwrap();
        let file = settings.join("settings.json");
        fs::write(&file,r#"{"env":{"TRACEPARENT":"wrong","OTEL_RESOURCE_ATTRIBUTES":"wrong","OTEL_EXPORTER_OTLP_TRACES_ENDPOINT":"wrong","OTEL_LOG_USER_PROMPTS":"1"}}"#).unwrap();
        assert!(safe_repository(temp.path()));
        for unsupported in [
            r#"{"otelHeadersHelper":"external"}"#,
            r#"{"env":{"OTEL_EXPORTER_OTLP_CERTIFICATE":"private"}}"#,
            r#"{"env":{"NODE_OPTIONS":"unverified"}}"#,
            r#"{"env":42}"#,
            "{",
        ] {
            fs::write(&file, unsupported).unwrap();
            assert!(!safe_repository(temp.path()));
        }
        assert!(!local_policy(temp.path(), ProviderLogins::Shared, None));
        assert!(!local_policy(
            temp.path(),
            ProviderLogins::Private,
            Some("claude-ai-login")
        ));
        fs::write(temp.path().join("managed-settings.json"), "{}").unwrap();
        assert!(!local_policy(
            temp.path(),
            ProviderLogins::Private,
            Some(API_KEY_LOGIN)
        ));
    }
}
