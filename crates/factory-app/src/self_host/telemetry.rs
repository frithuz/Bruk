//! The launcher owns the recording receiver and the independent SDK process.
//! Neither file paths nor commands cross the self-host handshake.
use super::*;
use factory_chat::{
    ChatEvent, ChatSessionStatus, ChatTurnControl, ChatTurnRequest, execute_chat_turn_blocking,
};
use factory_config::ProjectSandboxMode;
use factory_module_api::{
    agent::{AgentEvent, PromptOutcome, PromptRequest, StopReason, UsageReport, UsageScope},
    secret::SecretString,
};
use factory_modules::{
    AgentModules, ModuleHost, ModuleHostSlot,
    telemetry::{DIRECT_METRICS, DIRECT_TRACES},
};
use std::os::unix::fs::PermissionsExt;

type Check = Result<(), &'static str>;
const ID: &str = "acme.relay";
pub(super) const FLOW: &str = r#"
id: self-host
meta: {bruk: {name: Self host}}
initial: probe
states:
  probe:
    invoke:
      id: check
      src: bruk.shell
      input: {command: 'echo CONTENT_CANARY; test -f ready || { touch ready; exit 7; }'}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.exit_code == 0"}}
          target: review
        - target: wait
  wait:
    after:
      30ms: {target: probe}
  review:
    type: parallel
    states:
      pending:
        initial: gate
        states:
          gate:
            invoke:
              id: approve
              src: bruk.gate
              input: {prompt: CONTENT_CANARY}
              onDone: {target: done}
          done: {type: final}
      verify:
        initial: check
        states:
          check:
            invoke:
              id: verify
              src: bruk.shell
              input: {command: 'echo verified'}
              onDone: {target: done}
          done: {type: final}
    onDone: {target: done}
  done: {type: final}
"#;

pub(super) struct Peer(pub Arc<dyn AgentSessionCallbacks>, pub bool);
impl AgentSession for Peer {
    fn session_id(&self) -> &str {
        "reopen-me"
    }
    fn prompt(&self, _: PromptRequest, _: &CancelToken) -> Result<PromptOutcome, AgentError> {
        self.0.on_event(AgentEvent::message("CONTENT_CANARY"));
        let mut usage = UsageReport::new(UsageScope::Turn)
            .with_input_tokens(100)
            .with_output_tokens(20)
            .with_model("gpt-4o");
        if self.1 {
            usage = usage.with_cost_micros(12345).with_cost_is_estimate(true);
        }
        Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(usage))
    }
    fn cancel(&self) -> Result<(), AgentError> {
        Ok(())
    }
    fn close(&self) -> Result<(), AgentError> {
        Ok(())
    }
}

pub(super) fn install_bridge(
    host: &Arc<ModuleHost>,
    root: &Path,
    peer: u16,
    entry: &str,
    manifest: &str,
) -> Check {
    let package = root.join("sdk-example");
    let executable = package.join("bin").join(entry);
    // The desktop installs a fixed stdio bridge, never an executable supplied
    // on stdin. The launcher's unmodified SDK example handles every RPC.
    fs::create_dir_all(package.join("bin"))
        .and_then(|()| fs::write(package.join("module.json"), manifest))
        .and_then(|()| {
            fs::write(
                &executable,
                format!("#!/bin/sh\nexec /usr/bin/nc 127.0.0.1 {peer}\n"),
            )
        })
        .and_then(|()| fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)))
        .map_err(|_| "relay fixture")?;
    let installed = host
        .install_package(&package, &CancelToken::new())
        .map_err(|_| "relay install")?;
    host.approve_package(
        &host
            .review_package(installed.id())
            .map_err(|_| "relay review")?,
    )
    .map_err(|_| "relay approval")?;
    register_bridge(host)
}

pub(super) fn register_bridge(host: &Arc<ModuleHost>) -> Check {
    let (tx, rx) = mpsc::channel();
    host.rescan_native(move || {
        let _ = tx.send(());
    });
    for _ in 0..2 {
        rx.recv_timeout(LIMIT).map_err(|_| "relay registration")?;
    }
    Ok(())
}

fn install(host: &Arc<ModuleHost>, root: &Path, peer: u16, collector: u16) -> Check {
    install_bridge(
        host,
        root,
        peer,
        "relay",
        include_str!("../../../../examples/native-module/relay/module.json"),
    )?;
    host.save_module_settings(
        ID,
        &[("port".into(), json!(collector.to_string()))]
            .into_iter()
            .collect(),
    )
    .map_err(|_| "relay port")
}

pub(super) struct Probe {
    mode: String,
    port: u16,
}
impl Probe {
    pub(super) fn configure(
        app: &mut Headless,
        host: &Arc<ModuleHost>,
        root: &Path,
        options: &str,
    ) -> Result<Self, &'static str> {
        let mut args = options.split_whitespace();
        let mode = args.next().ok_or("missing probe")?;
        let mut port = || {
            args.next()
                .and_then(|p| p.parse::<u16>().ok())
                .filter(|p| *p > 0)
                .ok_or("probe port")
        };
        let probe = Self {
            mode: mode.into(),
            port: port()?,
        };
        let peer = port()?;
        if !host.telemetry.route_ids().is_empty() {
            return Err("unexpected default route");
        }
        app.press_key("mod+,").map_err(|_| "settings")?;
        for target in ["id:prefs-tab-telemetry", "id:prefs-otel-open"] {
            app.wait_for_within(target, LIMIT)
                .and_then(|()| app.press(target))
                .map_err(|_| target)?;
        }
        app.wait_for_within("id:prefs-otel-apply", LIMIT)
            .map_err(|_| "telemetry editor")?;
        app.press_window_close("preferences")
            .map_err(|_| "close settings")?;
        match mode {
            "off" => return Ok(probe),
            "direct" | "slow" | "denied" | "busy" | "offline" | "cancel" | "reset" | "rotate" => (),
            "viewer" | "relay" | "both" | "split" | "stop-relay" | "stop-direct" => {
                install(host, root, peer, probe.port)?
            }
            _ => return Err("probe mode"),
        }
        probe.save(
            host,
            mode != "relay",
            host.modules().iter().any(|m| m.id.as_str() == ID),
        )?;
        Ok(probe)
    }

    fn save(&self, host: &ModuleHost, direct: bool, relay: bool) -> Check {
        let mut page = host.telemetry_page().map_err(|_| "destinations")?;
        for (key, value) in [
            ("enabled", true),
            ("traces.traces", direct),
            ("metrics.metrics", direct),
            ("module.acme.relay.traces", relay),
            ("module.acme.relay.metrics", relay),
            ("module.acme.relay.chats", self.mode != "split"),
        ] {
            if relay || !key.starts_with("module.") {
                page.values.insert(key.into(), json!(value));
            }
        }
        for signal in ["traces", "metrics"] {
            page.values.insert(
                format!("{signal}.endpoint"),
                json!(format!("http://127.0.0.1:{}/v1/{signal}", self.port)),
            );
        }
        host.save_telemetry(
            &page,
            [
                SecretString::new(if direct { "Bearer KEY_CANARY" } else { "" }),
                SecretString::new(""),
            ],
        )
        .map_err(|_| "delivery settings")
    }

    pub(super) fn at_gate(
        &self,
        app: &mut Headless,
        host: &ModuleHost,
    ) -> Result<RunExecutionState, &'static str> {
        // The other parallel lane can take focus while this one waits. The
        // inbox exposes the pending review independently of the selected card.
        app.wait_for_within("text:Needs approval", LIMIT)
            .map_err(|_| "gate")?;
        if self.mode == "cancel" {
            app.press("id:wf-header-stop").map_err(|_| "stop run")?;
            return Ok(RunExecutionState::Stopped);
        }
        app.press_key("mod+i").map_err(|_| "open inbox")?;
        let button = "id:inbox-approve-review";
        app.wait_for_within(button, LIMIT)
            .map_err(|_| "pending review")?;
        if self.mode == "reset" || self.mode == "rotate" {
            app.wait_until("before settings change", LIMIT, |_| {
                [DIRECT_TRACES, DIRECT_METRICS].into_iter().all(|id| {
                    host.telemetry
                        .health(id)
                        .is_some_and(|h| h.last_success_ns.is_some())
                })
            })
            .map_err(|_| "wait for first delivery")?;
            if self.mode == "reset" {
                host.stop_telemetry(true).map_err(|_| "reset")?;
                let page = host.telemetry_page().map_err(|_| "read reset")?;
                if !host.telemetry.route_ids().is_empty() || page.values.contains_key("traces.key")
                {
                    return Err("reset retained a destination");
                }
            } else {
                host.save_telemetry(
                    &host.telemetry_page().map_err(|_| "read settings")?,
                    [
                        SecretString::new("Bearer ROTATED_CANARY"),
                        SecretString::new(""),
                    ],
                )
                .map_err(|_| "rotate")?;
            }
        }
        if self.mode.starts_with("stop-") {
            app.wait_until("before revocation", LIMIT, |_| {
                host.telemetry.route_ids().len() == 3
                    && [DIRECT_TRACES, DIRECT_METRICS, ID].into_iter().all(|id| {
                        host.telemetry
                            .health(id)
                            .is_some_and(|h| h.last_success_ns.is_some())
                    })
            })
            .map_err(|_| "pre-approval delivery")?;
            if self.mode == "stop-relay" {
                host.stop_native(&ModuleId::from_static(ID));
            } else {
                self.save(host, false, true)?;
            }
        }
        app.press(button).map_err(|_| "approval")?;
        Ok(RunExecutionState::Succeeded)
    }

    pub(super) fn chat(
        &self,
        app: &mut Headless,
        host: &Arc<ModuleHost>,
        root: &Path,
        repo: &Path,
        project_id: u64,
    ) -> Check {
        let provider = AgentProviderId::from_static("fixture");
        for resume in [false, true] {
            let request = ChatTurnRequest {
                account: None,
                session_id: "probe".into(),
                project_id,
                provider: provider.clone(),
                agent: None,
                model: Some("gpt-4o".into()),
                reasoning_effort: None,
                sandbox: ProjectSandboxMode::WorkspaceWrite,
                resume_session_id: resume.then(|| "reopen-me".into()),
                resume_via_module: resume,
                prompt: "CONTENT_CANARY".into(),
                attachments: vec![],
                working_dir: repo.to_owned(),
                worktree: None,
                runtime_dir: root.join("probe"),
                catalog: factory_workflows::definitions::BrukCatalog::builtin_only(),
                project_model_override: None,
                project_env: Default::default(),
                command_path: factory_types::CommandPath::Bruk,
                secret_resolver: None,
                secrets_cache: None,
                agent_modules: AgentModules::new(
                    ModuleHostSlot::running(host.clone()),
                    [provider.clone()],
                ),
                chat_mcp_trust: Default::default(),
                mcp_left_out: vec![],
                sandbox_network: Default::default(),
                subagents: Default::default(),
                quiet_timeout: None,
            };
            let (tx, rx) = mpsc::channel();
            let started = factory_types::system_time_now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| "fixture clock")?
                .as_nanos() as u64;
            if execute_chat_turn_blocking(&request, &ChatTurnControl::new(), &tx)
                != ChatSessionStatus::Idle
            {
                return Err("chat failed");
            }
            let total: u64 = rx
                .try_iter()
                .filter_map(|event| {
                    if let ChatEvent::Usage { tokens, .. } = event {
                        Some(tokens.value())
                    } else {
                        None
                    }
                })
                .sum();
            if total != 120 {
                return Err("chat usage");
            }
            // Let the healthy receivers acknowledge work before measuring
            // quit. A saturated builder can use up the entire 300 ms drain
            // budget before a local HTTP thread gets scheduled. The outage
            // cases still quit immediately while requests are outstanding.
            if !matches!(
                self.mode.as_str(),
                "denied" | "slow" | "busy" | "offline" | "off" | "reset" | "viewer"
            ) {
                app.wait_until("chat delivery", LIMIT, |_| {
                    [DIRECT_TRACES, DIRECT_METRICS, ID].into_iter().all(|id| {
                        (self.mode == "split" && id == ID)
                            || host
                                .telemetry
                                .health(id)
                                .is_none_or(|h| h.last_success_ns.is_some_and(|ts| ts >= started))
                    })
                })
                .map_err(|_| "chat delivery")?;
            }
        }
        if self.mode == "viewer" {
            trace_links::after(host)?;
        }
        if !host.telemetry.viewers("probe", true).is_empty() {
            return Err("unexpected viewer");
        }
        let quit = std::time::Instant::now();
        host.telemetry.shutdown();
        if quit.elapsed() > Duration::from_secs(1) {
            return Err("blocked shutdown");
        }
        // The SDK expects module.shutdown after its exporter drains. An EOF
        // from process exit alone reports a disconnected desktop to the peer.
        if host.native_revision(ID).is_some() {
            host.stop_native(&ModuleId::from_static(ID));
        }
        Ok(())
    }
}
