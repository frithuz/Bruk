use super::*;
use factory_chat::{
    ChatAttachment, ChatAttachmentUpload, ChatEvent, ChatSessionStatus, ChatTurnRequest,
    UsageCount, spawn_chat_turn,
};

impl Fixture {
    fn chat(&self, sandbox: ProjectSandboxMode) -> ChatTurnRequest {
        let provider = AGENT.provider_id();
        ChatTurnRequest {
            account: None,
            session_id: "chat-modules".to_owned(),
            project_id: 7,
            provider,
            agent: None,
            model: None,
            reasoning_effort: None,
            sandbox,
            resume_session_id: None,
            resume_via_module: false,
            prompt: "inspect".to_owned(),
            attachments: Vec::new(),
            working_dir: self.repo.clone(),
            worktree: None,
            runtime_dir: self
                .repo
                .parent()
                .unwrap()
                .join("chats")
                .join("chat-modules"),
            catalog: BrukCatalog::load_for_project(&self.repo),
            project_model_override: None,
            project_env: Default::default(),
            command_path: factory_types::CommandPath::Bruk,
            secret_resolver: None,
            secrets_cache: None,
            agent_modules: self.modules(),
            chat_mcp_trust: Default::default(),
            mcp_left_out: Vec::new(),
            sandbox_network: SandboxNetworkPolicy::default(),
            subagents: SubagentSettings::default(),
            quiet_timeout: None,
        }
    }
}

fn turn(req: ChatTurnRequest, stop: bool) -> (String, String) {
    let expected_usage = if req.prompt == "delegate" { 2100 } else { 1050 };
    let steering = req.prompt == "inspect";
    let (control, rx) = spawn_chat_turn(req);
    let deadline = Instant::now() + WAIT;
    let mut reply = String::new();
    let mut session = None;
    let mut used = 0;
    loop {
        match rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
        {
            ChatEvent::ProviderSessionStarted { session_id, .. } => {
                session = Some(session_id);
                if steering {
                    assert!(control.push_message("also verify"));
                }
            }
            ChatEvent::ToolStarted { .. } if stop => control.stop(),
            ChatEvent::AssistantMessage { text } => reply.push_str(&text),
            ChatEvent::Usage {
                tokens: UsageCount::Turn(tokens),
                ..
            } => used += tokens,
            ChatEvent::TurnFinished { status, error } => {
                if stop {
                    assert_eq!(status, ChatSessionStatus::Stopped, "{error:?}");
                } else {
                    assert_eq!(status, ChatSessionStatus::Idle, "{error:?}");
                }
                break;
            }
            _ => {}
        }
    }
    assert_eq!(used, expected_usage, "{reply}");
    (session.unwrap(), reply)
}

pub(super) fn exercise(f: &Fixture) {
    let mut first = f.chat(ProjectSandboxMode::ReadOnly);
    let file = f.repo.parent().unwrap().join("shot.png");
    let bytes = b"\x89PNG mock";
    fs::write(&file, bytes).unwrap();
    first.attachments.push(ChatAttachmentUpload {
        source: file,
        attachment: ChatAttachment {
            name: "shot.png".to_owned(),
            path: first.runtime_dir.join("attachments/shot.png"),
            mime_type: "image/png".to_owned(),
            size_bytes: bytes.len() as u64,
        },
    });
    let (id, reply) = turn(first, false);
    assert!(
        reply.contains("Saw the image.") && reply.contains("Got also verify"),
        "{reply}"
    );
    let mut next = f.chat(ProjectSandboxMode::ReadOnly);
    next.resume_session_id = Some(id.clone());
    next.resume_via_module = true;
    next.prompt = "resume".into();
    // Replayed history must not leak into the new reply.
    assert_eq!(turn(next, false), (id.clone(), format!("resumed {id}")));

    let mut lead = f.chat(ProjectSandboxMode::WorkspaceWrite);
    lead.agent = Some("lead".into());
    lead.prompt = "delegate".into();
    let (_, report) = turn(lead, false);
    assert!(report.contains("Helper found three."), "{report}");

    let mut held = f.chat(ProjectSandboxMode::WorkspaceWrite);
    held.prompt = "hold".into();
    let (_, reply) = turn(held, true);
    assert!(!reply.contains("Never stopped."));
}
