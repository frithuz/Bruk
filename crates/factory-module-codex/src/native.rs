//! App-server reads its exporter before thread/start. Only the local
//! endpoint belongs in the generated file. A fresh process owns each parent.
use factory_acp::install::{AgentLaunch, package_version};
use factory_module_api::{
    HostInfo, ProviderLogins,
    agent::{AgentSessionCallbacks, NativeTrace},
    services::ProcessSpec,
};
use std::{fs, path::Path};

const PACKAGE: &str = "@agentclientprotocol/codex-acp";

pub(super) fn for_launch(
    launch: &AgentLaunch,
    home: &Path,
    host: &HostInfo,
    callbacks: &dyn AgentSessionCallbacks,
) -> Option<NativeTrace> {
    if !(callbacks.native_trace_requested() || callbacks.codex_rollout_requested())
        || host.os != "macos"
        || !matches!(launch.version.as_str(), "2.14.1" | "2.16.1")
    {
        return None;
    }
    let runtime = package_version(&launch.install_dir, PACKAGE, "@openai/codex")?;
    callbacks.on_codex_launch(&launch.version, &runtime);
    if !callbacks.native_trace_requested() || !local_policy(home, host.provider_logins) {
        return None;
    }
    callbacks.native_trace(&launch.version, &runtime, None)
}

// Avoid replacing system, MDM and cloud-account policy with a private
// route. Unknown account modes and inaccessible policy files fail closed.
fn local_policy(home: &Path, logins: ProviderLogins) -> bool {
    if [
        "/etc/codex/config.toml",
        "/etc/codex/managed_config.toml",
        "/etc/codex/requirements.toml",
        "/Library/Managed Preferences/com.openai.codex.plist",
        "/Library/Managed Preferences/com.openai.codex.config.plist",
    ]
    .iter()
    .any(|file| Path::new(file).try_exists().unwrap_or(true))
    {
        return false;
    }
    local_account(home, logins)
}
fn local_account(home: &Path, logins: ProviderLogins) -> bool {
    let path = home.join("auth.json");
    match fs::symlink_metadata(&path) {
        Err(err) => err.kind() == std::io::ErrorKind::NotFound && logins == ProviderLogins::Private,
        Ok(metadata) if metadata.is_file() && metadata.len() < 65536 => {
            // Select the account mode only. Never put authentication in the
            // trace, pass it to the receiver or log an invalid document.
            fs::read(path)
                .ok()
                .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
                .is_some_and(|v| v["auth_mode"] == "apikey" && v["tokens"].is_null())
        }
        _ => false,
    }
}

pub(super) fn configure(config: &mut toml::Table, route: &NativeTrace) {
    let endpoint = route.endpoint.clone();
    let settings = toml::toml! {
        [otel]
        exporter = "none"
        metrics_exporter = "none"
        log_user_prompt = false
        log_agent_responses = false
        [otel.trace_exporter.otlp-http]
        endpoint = (endpoint)
        protocol = "binary"
    };
    config.extend(settings);
}

pub(super) fn protect(
    mut spec: ProcessSpec,
    route: Option<&NativeTrace>,
    exclude: &mut Vec<String>,
) -> ProcessSpec {
    spec = spec
        .with_env_remove_prefix("OTEL_")
        .with_env_remove("BAGGAGE")
        .with_env_remove("NODE_OPTIONS")
        .with_env_remove("NODE_PATH")
        .with_env_remove("MODEL_PROVIDER");
    if let Some(route) = route {
        for key in ["TRACEPARENT", "TRACESTATE", "OTEL_*", "BAGGAGE"] {
            if !exclude.iter().any(|k| k == key) {
                exclude.push(key.to_string())
            }
        }
        spec.with_required_env("TRACEPARENT", &route.traceparent)
            .with_required_env("TRACESTATE", &route.tracestate)
            .with_env_keep("OTEL_RESOURCE_ATTRIBUTES")
            .with_required_env(
                "OTEL_RESOURCE_ATTRIBUTES",
                format!("bruk.operation={}", route.resource),
            )
    } else {
        spec.with_env_remove("TRACEPARENT")
            .with_env_remove("TRACESTATE")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn account_policy_and_process_only_parent() {
        let dir = tempfile::tempdir().unwrap();
        let eligible = || local_account(dir.path(), ProviderLogins::Private);
        assert!(eligible());
        assert!(!local_account(dir.path(), ProviderLogins::Shared));
        fs::write(dir.path().join("auth.json"), r#"{"auth_mode":"chatgpt"}"#).unwrap();
        assert!(!eligible());
        fs::write(dir.path().join("auth.json"), r#"{"auth_mode":"apikey"}"#).unwrap();
        assert!(eligible());
        let route = NativeTrace {
            traceparent: "expected-context".into(),
            tracestate: "bruk=abc".into(),
            endpoint: "http://127.0.0.1:1234/key/v1/traces".into(),
            resource: "opaque".into(),
        };
        let mut config = toml::Table::new();
        configure(&mut config, &route);
        let saved = toml::to_string(&config).unwrap();
        assert_eq!(
            config["otel"]["trace_exporter"]["otlp-http"]["endpoint"].as_str(),
            Some(route.endpoint.as_str())
        );
        assert!(!saved.contains("expected-context") && !saved.contains("opaque"));
        let mut exclude = vec![];
        let spec = protect(ProcessSpec::new("node"), Some(&route), &mut exclude);
        assert_eq!(spec.env["TRACEPARENT"], route.traceparent);
        assert!(exclude.iter().any(|k| k == "TRACEPARENT"));
        assert!(!spec.removes_var("OTEL_RESOURCE_ATTRIBUTES"));
        assert!(spec.removes_var("OTEL_EXPORTER_OTLP_HEADERS") && spec.removes_var("NODE_OPTIONS"));
        let spec = protect(ProcessSpec::new("node"), None, &mut vec![]);
        assert!(spec.removes_var("TRACEPARENT") && spec.removes_var("TRACESTATE"));
    }
}
