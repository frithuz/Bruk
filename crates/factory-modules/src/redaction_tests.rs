//! Redaction end to end (BRUK-2): the fake ACP agent made to behave like Claude, Codex and
//! Antigravity streams a secret in pieces through the module host, with usage, plan and tool-call
//! updates between them.

use std::{
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::Duration,
};

use factory_acp::testing::{FakeTurn, FakeTurnEnd};
use factory_module_api::{
    CancelToken,
    agent::{AgentEvent, PromptRequest, SandboxMode},
};
use serde_json::json;

use crate::{
    SessionEnvironment, SessionEventSink, SessionRequest, lock,
    sandbox_tests::{Agent, Fixture, fixture, fixture_with},
};

const SECRET: &str = "lin_api_SECRET0123456789";
const REDACTED: &str = "[secret:LINEAR_API_KEY]";

/// What a session passed on, which a test can wait on.
#[derive(Default)]
struct Recorded {
    events: Mutex<Vec<AgentEvent>>,
    added: Condvar,
}

impl Recorded {
    fn sink(self: &Arc<Self>) -> Arc<dyn SessionEventSink> {
        let recorded = Arc::clone(self);
        Arc::new(move |event: AgentEvent| {
            lock(&recorded.events).push(event);
            recorded.added.notify_all();
        })
    }

    /// Waits up to `limit` for an event from the `from`th on that `matches`, and says whether one
    /// came.
    fn wait_for(
        &self,
        from: usize,
        limit: Duration,
        matches: impl Fn(&AgentEvent) -> bool,
    ) -> bool {
        let found = |events: &Vec<AgentEvent>| events.iter().skip(from).any(&matches);
        let events = lock(&self.events);
        let (events, _) = self
            .added
            .wait_timeout_while(events, limit, |events| !found(events))
            .unwrap_or_else(PoisonError::into_inner);
        found(&events)
    }
}

/// A workspace-write session whose environment holds `SECRET`.
fn request(f: &Fixture) -> SessionRequest {
    f.request(SandboxMode::WorkspaceWrite)
        .with_environment(SessionEnvironment::new().with_secret("LINEAR_API_KEY", SECRET))
}

/// The message (or thought) chunks the sink got, joined together.
fn shown(events: &[AgentEvent], thought: bool) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::MessageChunk { text } if !thought => Some(text.as_str()),
            AgentEvent::ThoughtChunk { text } if thought => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// Thinks about `SECRET` and then replies with it, each split across chunks, with usage, plan
/// and tool-call updates between the pieces.
fn split_secret(turn: &mut FakeTurn) -> FakeTurnEnd {
    turn.thought("Checking lin_api_");
    turn.context(1_000, 200_000);
    turn.thought("SECRET0123456789 works");
    turn.tool_call(json!({
        "toolCallId": "t1", "title": "Read .env", "kind": "read", "status": "pending",
    }));
    turn.message("Your key is lin_api_SE");
    turn.context(1_200, 200_000);
    turn.update(json!({
        "sessionUpdate": "plan",
        "entries": [{ "content": "Answer", "priority": "high", "status": "in_progress" }],
    }));
    turn.message("CRET01234");
    turn.tool_call_update(json!({ "toolCallId": "t1", "status": "completed" }));
    turn.add_cost(0.01, 1_300, 200_000);
    turn.message("56789, keep it safe.");
    FakeTurnEnd::end_turn()
}

#[test]
fn a_secret_split_across_chunks_with_metadata_between_never_shows() {
    let reply = format!("Your key is {REDACTED}, keep it safe.");
    for agent in [Agent::Claude, Agent::Codex, Agent::Antigravity] {
        let f = fixture(agent, split_secret);
        let (session, events) = f.open(request(&f));
        let outcome = session
            .prompt(PromptRequest::text("What's my key?"), &CancelToken::new())
            .unwrap();
        let events = lock(&events).clone();

        assert_eq!(shown(&events, false), reply, "{agent:?}: {events:?}");
        assert_eq!(
            shown(&events, true),
            format!("Checking {REDACTED} works"),
            "{agent:?}: {events:?}"
        );
        for event in &events {
            let json = serde_json::to_string(event).unwrap();
            assert!(!json.contains("lin_api"), "{agent:?}: {json}");
        }
        assert_eq!(outcome.message_text, reply, "{agent:?}: what Bruk stores");

        // The metadata came through, and none of it ended the reply: only the turn's end did.
        let count = |matches: fn(&AgentEvent) -> bool| events.iter().filter(|e| matches(e)).count();
        assert_eq!(count(|e| matches!(e, AgentEvent::Usage(_))), 4, "{agent:?}");
        assert_eq!(count(|e| matches!(e, AgentEvent::PlanUpdated { .. })), 1);
        assert_eq!(count(|e| matches!(e, AgentEvent::ToolCallUpdated(_))), 1);
        assert_eq!(count(|e| *e == AgentEvent::MessageBoundary), 1, "{agent:?}");
        assert_eq!(count(|e| *e == AgentEvent::ThoughtBoundary), 1, "{agent:?}");
        let last_chunk = events
            .iter()
            .rposition(|e| matches!(e, AgentEvent::MessageChunk { .. }));
        assert_eq!(
            events.get(last_chunk.unwrap() + 1),
            Some(&AgentEvent::MessageBoundary),
            "{agent:?}: {events:?}"
        );
    }
}

#[test]
fn the_final_message_after_a_tool_call_keeps_all_its_redacted_chunks() {
    let f = fixture(Agent::Claude, |turn| {
        turn.message("Now the diffs.");
        turn.tool_call(json!({
            "toolCallId": "diff", "title": "git diff", "kind": "read", "status": "completed",
        }));
        turn.message("Result: lin_api_SE");
        turn.message("CRET0123456789");
        FakeTurnEnd::end_turn()
    });
    let (session, _) = f.open(request(&f));
    let outcome = session
        .prompt(PromptRequest::text("Review"), &CancelToken::new())
        .unwrap();
    assert_eq!(
        outcome.message_text,
        format!("Now the diffs.Result: {REDACTED}")
    );
    assert_eq!(outcome.final_message, Some(format!("Result: {REDACTED}")));
}

#[test]
fn a_replayed_history_shows_redacted_when_the_session_opens_and_is_not_stored_with_the_next_reply()
{
    let f = fixture_with(Agent::Claude, |fake| {
        // Without session/resume, reopening loads the session and replays its history.
        fake.with_capabilities(json!({ "sessionCapabilities": { "resume": null } }))
            .on_prompt(|turn| {
                turn.message("Nothing new.");
                FakeTurnEnd::end_turn()
            })
    });
    let earlier = format!("It is {SECRET}.");
    f.fake.add_session(
        "old-1",
        &[("user", "What's my key?"), ("agent", earlier.as_str())],
        0.0,
    );

    let (session, events) = f.open(
        request(&f)
            .with_resume_session_id("old-1")
            .with_replay_history(true),
    );
    assert_eq!(f.fake.received("session/load").len(), 1);
    let replayed = lock(&events).clone();
    assert_eq!(
        shown(&replayed, false),
        format!("It is {REDACTED}."),
        "{replayed:?}"
    );
    assert_eq!(replayed.last(), Some(&AgentEvent::MessageBoundary));

    let outcome = session
        .prompt(PromptRequest::text("Anything new?"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.message_text, "Nothing new.");
    let turn = lock(&events)[replayed.len()..].to_vec();
    assert_eq!(shown(&turn, false), "Nothing new.", "{turn:?}");
    assert_eq!(turn.last(), Some(&AgentEvent::MessageBoundary));
}

/// Text the agent sends after a turn's answer is closed off before the next turn: it shows,
/// redacted and with its own boundary, and isn't stored as part of the next reply.
#[test]
fn text_sent_after_a_turns_answer_is_closed_off_before_the_next_turn() {
    let f = fixture(Agent::Claude, |turn| {
        let reply = if turn.prompt_text() == "First?" {
            "First."
        } else {
            "Second."
        };
        turn.message(reply);
        FakeTurnEnd::end_turn()
    });
    let recorded = Arc::new(Recorded::default());
    let session = f.open_with(request(&f), recorded.sink());
    let events = &recorded.events;
    let first = session
        .prompt(PromptRequest::text("First?"), &CancelToken::new())
        .unwrap();
    assert_eq!(first.message_text, "First.");
    let after_first = lock(events).len();

    // The text is held back while a secret could still run on, so wait for the plan update that
    // follows it to know it has arrived.
    let id = session.session_id().to_owned();
    f.fake.send_update(
        &id,
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": format!("Also, your key is {SECRET}") },
        }),
    );
    f.fake.send_update(
        &id,
        json!({
            "sessionUpdate": "plan",
            "entries": [{ "content": "Wait", "priority": "low", "status": "pending" }],
        }),
    );
    assert!(
        recorded.wait_for(after_first, Duration::from_secs(10), |event| {
            matches!(event, AgentEvent::PlanUpdated { .. })
        }),
        "the late updates never arrived"
    );

    let second = session
        .prompt(PromptRequest::text("Second?"), &CancelToken::new())
        .unwrap();
    assert_eq!(second.message_text, "Second.");
    let since = lock(events)[after_first..].to_vec();
    assert_eq!(
        shown(&since, false),
        format!("Also, your key is {REDACTED}Second."),
        "{since:?}"
    );
    for event in &since {
        let json = serde_json::to_string(event).unwrap();
        assert!(!json.contains("lin_api"), "{json}");
    }
    let second_reply = since
        .iter()
        .position(
            |event| matches!(event, AgentEvent::MessageChunk { text } if text.contains("Second.")),
        )
        .unwrap();
    assert_eq!(
        since[..second_reply]
            .iter()
            .filter(|event| **event == AgentEvent::MessageBoundary)
            .count(),
        1,
        "the late text has a boundary of its own: {since:?}"
    );
}
