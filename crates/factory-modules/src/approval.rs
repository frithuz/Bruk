//! Asking people about individual MCP changes in read-only chats (BRUK-775) and about
//! workspace-write network requests and sandbox escapes when the project's policy
//! says to ask (BRUK-89).
//!
//! The host gives each question an id of its own and shows it through the session's
//! [`PermissionPrompter`]: the runner puts it in the Inbox, a chat shows it in the running turn.
//! The answer comes back through [`ModuleHost::answer_permission`](crate::ModuleHost::answer_permission)
//! with that id, and only while the question still waits, so an answer left over from another
//! question (in the Inbox, say) can never decide this one. A question nobody answers within the
//! session's wait is denied, and one whose turn is stopped or ends is withdrawn.
//!
//! People are only ever asked to allow a request once: the prompt carries no options, the host
//! answers with the agent's "allow once" option, and requests whose agent offers only "allow
//! always" aren't asked about at all.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use factory_module_api::agent::ToolKind;
use serde::{Deserialize, Serialize};

use crate::lock;

/// Only a simple executable name can go in a permission audit line. Never
/// try to evaluate a shell expression or log assignments, arguments or URLs.
pub fn permission_program(command: Option<&str>) -> &str {
    let Some(first) = command.and_then(|cmd| cmd.split_whitespace().next()) else {
        return "-";
    };
    if first
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._-+".contains(&b))
    {
        return first
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("-");
    }
    "redacted"
}

/// The host supplied by an agent may include a port. Omit unexpected
/// userinfo, queries, paths and malformed hosts from the audit trail.
pub fn permission_host(host: Option<&str>) -> &str {
    let Some(host) = host.map(str::trim) else {
        return "-";
    };
    if host.parse::<std::net::Ipv6Addr>().is_ok()
        || host.parse::<std::net::SocketAddrV6>().is_ok()
        || host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .is_some_and(|h| h.parse::<std::net::Ipv6Addr>().is_ok())
    {
        return host;
    }
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.parse::<u16>().is_ok() => name,
        _ => host,
    };
    if !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        host
    } else {
        "redacted"
    }
}

#[test]
fn permission_logs_omit_arguments_assignments_and_urls() {
    assert_eq!(permission_program(Some("/usr/bin/curl -H secret")), "curl");
    assert_eq!(
        permission_program(Some("KEY=secret/bin/git git")),
        "redacted"
    );
    assert_eq!(
        permission_program(Some("https://user:secret@host/token")),
        "redacted"
    );
    assert_eq!(permission_host(Some("host:8080")), "host:8080");
    assert_eq!(permission_host(Some("[::1]:80")), "[::1]:80");
    for input in [
        "host:secret",
        "user@host",
        "host?token",
        "host/path",
        "user:token@host",
    ] {
        assert_eq!(permission_host(Some(input)), "redacted");
    }
}

/// A question for people: may the agent go ahead with this, once? A run's history saves it with
/// the event that asked it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionPrompt {
    /// The question's own id: answer it with this.
    pub id: String,
    /// The agent's name (`Claude`).
    pub agent: String,
    /// The tool call it is about.
    pub tool_call_id: String,
    /// Redacted.
    pub title: String,
    /// The pending change, with sensitive fields and registered secrets masked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_arguments: Option<String>,
    pub kind: ToolKind,
    /// The host the agent's sandbox asks to reach (Claude's network requests).
    pub network_host: Option<String>,
    /// The command line, redacted, when it's a command.
    pub command: Option<String>,
    /// Allowing it runs the command outside the agent's sandbox altogether (a Codex escalation
    /// runs with no sandbox at all), so it can change any file and reach any host the user can.
    pub escapes_sandbox: bool,
    /// Where the session works.
    pub working_dir: PathBuf,
    /// How long the question waits before it's denied.
    pub timeout: Duration,
    /// The subagent whose session asks, for a question from a child (BRUK-113).
    pub subagent: Option<PromptSubagent>,
}

/// The subagent a question comes from, and the agent that started it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptSubagent {
    /// `Reviewer (reviewer-1)`.
    pub label: String,
    /// The agent that started it: the step's or the chat's Bruk agent (`Lead`), or its agent's
    /// name when it has none.
    pub parent: String,
}

impl PermissionPrompt {
    /// What the agent asks to do, to follow "Allow …": `reach registry.npmjs.org`,
    /// `run “curl https://example.com” outside its sandbox`.
    pub fn action(&self) -> String {
        if self.mcp_arguments.is_some() {
            return format!("use {}", self.title);
        }
        let what = self.command.as_deref().unwrap_or(&self.title);
        match (&self.network_host, self.escapes_sandbox) {
            (Some(host), false) => format!("reach {host}"),
            (Some(host), true) => {
                format!("reach {host} and run \u{201c}{what}\u{201d} outside its sandbox")
            }
            (None, true) => format!("run \u{201c}{what}\u{201d} outside its sandbox"),
            (None, false) => format!("go ahead with \u{201c}{what}\u{201d}"),
        }
    }

    /// The question itself: "Allow Claude to reach registry.npmjs.org?"
    pub fn question(&self) -> String {
        if self.mcp_arguments.is_some() {
            return format!(
                "Allow {} to make this change with {}?",
                self.agent, self.title
            );
        }
        match (&self.network_host, self.escapes_sandbox) {
            (Some(host), false) => format!("Allow {} to reach {host}?", self.agent),
            (_, true) => format!("Allow {} to run a command outside its sandbox?", self.agent),
            (None, false) => format!("Allow {} to go ahead?", self.agent),
        }
    }

    /// What to warn people about before they allow it: a sandbox escape runs with no sandbox
    /// at all, not merely with the access it asked for.
    pub fn warning(&self) -> Option<String> {
        self.escapes_sandbox.then(|| {
            "Allowing this runs the command with no sandbox at all, not just with network access: it can change any file and reach any host your account can."
                .to_owned()
        })
    }

    /// How long it waits, for people: "10 minutes".
    pub fn timeout_label(&self) -> String {
        wait_label(self.timeout)
    }
}

/// An answer to a [`PermissionPrompt`]. There is no "allow always".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PermissionAnswer {
    AllowOnce,
    Deny,
}

/// How a [`PermissionPrompt`] stopped waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptSettled {
    /// Someone allowed it once.
    Allowed,
    /// Someone denied it.
    Denied,
    /// Nobody answered in time, so it was denied.
    TimedOut,
    /// The turn was stopped or ended first; the agent was told no.
    Withdrawn,
}

impl PromptSettled {
    /// How the Inbox and chats record it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Allowed => "Allowed once",
            Self::Denied => "Denied",
            Self::TimedOut => "Denied: nobody answered in time",
            Self::Withdrawn => "No longer needed: the turn ended",
        }
    }
}

/// Where a session's questions go: the runner's step (the Inbox) or the chat's turn. Both
/// methods are called on the thread that waits for the answer; keep them short.
pub trait PermissionPrompter: Send + Sync {
    /// Shows `prompt`. The answer comes through
    /// [`ModuleHost::answer_permission`](crate::ModuleHost::answer_permission) with
    /// `prompt.id`, which already accepts it.
    fn show(&self, prompt: &PermissionPrompt);

    /// The prompt `prompt_id` doesn't wait any more: take it down.
    fn settled(&self, prompt_id: &str, how: PromptSettled);
}

/// Formats a wait for people: "10 minutes", "1 minute", "30 seconds".
pub(crate) fn wait_label(wait: Duration) -> String {
    factory_types::format_span(wait)
}

enum Outcome {
    Waiting,
    Answered(PermissionAnswer),
    Withdrawn,
}

struct Waiting {
    session: u64,
    outcome: Outcome,
}

/// The questions waiting for an answer, across every session of the host.
pub(crate) struct PermissionBroker {
    /// Makes ids unique to this host, so one from another run of Bruk never matches.
    nonce: String,
    next: AtomicU64,
    waiting: Mutex<HashMap<String, Waiting>>,
    changed: Condvar,
    /// How many waits are waiting, for tests to answer once one is.
    #[cfg(test)]
    blocked: AtomicU64,
}

impl PermissionBroker {
    pub(crate) fn new() -> Arc<Self> {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        Arc::new(Self {
            nonce: nonce[..12].to_owned(),
            next: AtomicU64::new(0),
            waiting: Mutex::new(HashMap::new()),
            changed: Condvar::new(),
            #[cfg(test)]
            blocked: AtomicU64::new(0),
        })
    }

    /// Opens a question for `session` and returns its id. Answers count from now on, so open
    /// it before showing it.
    pub(crate) fn open(&self, session: u64) -> String {
        let n = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("perm-{}-{n}", self.nonce);
        lock(&self.waiting).insert(
            id.clone(),
            Waiting {
                session,
                outcome: Outcome::Waiting,
            },
        );
        id
    }

    /// Answers the question `id`, if it still waits for one. False for a question that was
    /// answered, timed out, withdrawn or never asked.
    pub(crate) fn answer(&self, id: &str, answer: PermissionAnswer) -> bool {
        let mut waiting = lock(&self.waiting);
        match waiting.get_mut(id) {
            Some(question) if matches!(question.outcome, Outcome::Waiting) => {
                question.outcome = Outcome::Answered(answer);
                self.changed.notify_all();
                true
            }
            _ => false,
        }
    }

    /// Withdraws every question of `session` still waiting (Stop, or the session closing).
    pub(crate) fn withdraw_session(&self, session: u64) {
        let mut waiting = lock(&self.waiting);
        let mut any = false;
        for question in waiting.values_mut() {
            if question.session == session && matches!(question.outcome, Outcome::Waiting) {
                question.outcome = Outcome::Withdrawn;
                any = true;
            }
        }
        if any {
            self.changed.notify_all();
        }
    }

    /// Waits up to `timeout` for the question `id` to be answered or withdrawn, then closes it:
    /// later answers to it are refused.
    pub(crate) fn wait(&self, id: &str, timeout: Duration) -> PromptSettled {
        let deadline = Instant::now() + timeout;
        let mut waiting = lock(&self.waiting);
        let settled = loop {
            match waiting.get(id).map(|question| &question.outcome) {
                Some(Outcome::Answered(PermissionAnswer::AllowOnce)) => {
                    break PromptSettled::Allowed;
                }
                Some(Outcome::Answered(PermissionAnswer::Deny)) => break PromptSettled::Denied,
                Some(Outcome::Withdrawn) | None => break PromptSettled::Withdrawn,
                Some(Outcome::Waiting) => {}
            }
            let now = Instant::now();
            if now >= deadline {
                break PromptSettled::TimedOut;
            }
            #[cfg(test)]
            {
                self.blocked.fetch_add(1, Ordering::SeqCst);
                self.changed.notify_all();
            }
            waiting = self
                .changed
                .wait_timeout(waiting, deadline - now)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
            #[cfg(test)]
            self.blocked.fetch_sub(1, Ordering::SeqCst);
        };
        waiting.remove(id);
        settled
    }

    #[cfg(test)]
    pub(crate) fn waiting_count(&self) -> usize {
        lock(&self.waiting).len()
    }

    /// Waits up to `limit` until a wait is waiting for its answer, and says whether one is.
    #[cfg(test)]
    pub(crate) fn wait_for_a_waiter(&self, limit: Duration) -> bool {
        let waiting = lock(&self.waiting);
        let _waiting = self
            .changed
            .wait_timeout_while(waiting, limit, |_| self.blocked.load(Ordering::SeqCst) == 0)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.blocked.load(Ordering::SeqCst) > 0
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn an_answer_counts_only_for_its_own_question_while_it_waits() {
        let broker = PermissionBroker::new();
        let first = broker.open(1);
        let second = broker.open(1);
        assert_ne!(first, second);
        assert!(!broker.answer("perm-elsewhere-1", PermissionAnswer::AllowOnce));

        assert!(broker.answer(&second, PermissionAnswer::Deny));
        // Taken: a second answer, or a different one, changes nothing.
        assert!(!broker.answer(&second, PermissionAnswer::AllowOnce));
        assert_eq!(
            broker.wait(&second, Duration::from_secs(5)),
            PromptSettled::Denied
        );
        // Closed: answering it later is stale.
        assert!(!broker.answer(&second, PermissionAnswer::AllowOnce));

        let waiter = {
            let broker = Arc::clone(&broker);
            let first = first.clone();
            thread::spawn(move || broker.wait(&first, Duration::from_secs(5)))
        };
        // Answered once its wait waits.
        assert!(broker.wait_for_a_waiter(Duration::from_secs(5)));
        assert!(broker.answer(&first, PermissionAnswer::AllowOnce));
        assert_eq!(waiter.join().unwrap(), PromptSettled::Allowed);
        assert_eq!(broker.waiting_count(), 0);
    }

    #[test]
    fn a_question_nobody_answers_times_out_and_later_answers_are_stale() {
        let broker = PermissionBroker::new();
        let id = broker.open(7);
        assert_eq!(broker.wait(&id, Duration::ZERO), PromptSettled::TimedOut);
        assert!(!broker.answer(&id, PermissionAnswer::AllowOnce));
        assert_eq!(broker.waiting_count(), 0);
    }

    #[test]
    fn withdrawing_a_session_settles_only_its_questions() {
        let broker = PermissionBroker::new();
        let mine = broker.open(1);
        let other = broker.open(2);
        broker.withdraw_session(1);
        assert_eq!(
            broker.wait(&mine, Duration::from_secs(5)),
            PromptSettled::Withdrawn
        );
        assert!(!broker.answer(&mine, PermissionAnswer::AllowOnce));
        assert!(broker.answer(&other, PermissionAnswer::AllowOnce));
        assert_eq!(
            broker.wait(&other, Duration::from_secs(5)),
            PromptSettled::Allowed
        );
    }

    #[test]
    fn ids_differ_from_host_to_host() {
        let (a, b) = (PermissionBroker::new(), PermissionBroker::new());
        let id = a.open(1);
        assert!(!b.answer(&id, PermissionAnswer::AllowOnce));
        assert!(a.answer(&id, PermissionAnswer::AllowOnce));
    }

    #[test]
    fn prompts_say_what_allowing_does() {
        let mut prompt = PermissionPrompt {
            id: "perm-1".into(),
            agent: "Codex".into(),
            tool_call_id: "t1".into(),
            title: "curl".into(),
            mcp_arguments: None,
            kind: ToolKind::Execute,
            network_host: None,
            command: Some("curl https://example.com".into()),
            escapes_sandbox: true,
            working_dir: PathBuf::from("/w"),
            timeout: Duration::from_secs(600),
            subagent: None,
        };
        assert_eq!(
            prompt.question(),
            "Allow Codex to run a command outside its sandbox?"
        );
        assert_eq!(
            prompt.action(),
            "run \u{201c}curl https://example.com\u{201d} outside its sandbox"
        );
        assert!(prompt.warning().unwrap().contains("no sandbox at all"));
        assert_eq!(prompt.timeout_label(), "10 minutes");

        prompt.agent = "Claude".into();
        prompt.kind = ToolKind::Other;
        prompt.command = None;
        prompt.escapes_sandbox = false;
        prompt.network_host = Some("registry.npmjs.org".into());
        assert_eq!(
            prompt.question(),
            "Allow Claude to reach registry.npmjs.org?"
        );
        assert_eq!(prompt.action(), "reach registry.npmjs.org");
        assert_eq!(prompt.warning(), None);
        assert_eq!(wait_label(Duration::from_secs(60)), "1 minute");
        assert_eq!(wait_label(Duration::from_secs(90)), "90 seconds");
        assert_eq!(wait_label(Duration::from_millis(250)), "250 ms");
    }
}
