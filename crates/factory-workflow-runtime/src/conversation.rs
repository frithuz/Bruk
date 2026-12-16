//! A completed turn can leave its invocation pending without an issued
//! operation. Only the next answer or an explicit review can reopen it.
use crate::{
    checkpoint::HostState,
    execution::{Execution, Lane, VisitResult},
    session::Session,
};
use factory_types::{AgentProviderId, AgentQuestion};
use factory_workflows::{
    RunUsage,
    machine::{Event, WorkId},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub provider: AgentProviderId,
    pub module: String,
    pub session: String,
    pub access: String,
    pub left_out: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conversation {
    pub identity: Identity,
    pub scope: Scope,
    pub round: u64,
    pub state: State,
    pub usage: RunUsage,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    Waiting(Vec<AgentQuestion>),
    Reply(String),
    Complete,
}

/// Even two read-only lanes sharing a checkout, or two calls of the
/// same composite, have distinct conversation namespaces.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub(crate) frame: Option<String>,
    pub(crate) lanes: Vec<Lane>,
}

impl Conversation {
    pub fn pending(&self, id: &WorkId) -> Option<(String, &[AgentQuestion])> {
        let State::Waiting(questions) = &self.state else {
            return None;
        };
        Some((
            format!("{}:questions:{}:{}", id.run_id, id.attempt, self.round),
            questions,
        ))
    }

    pub fn answer(&mut self, id: &WorkId, key: &str, answers: &[String]) -> Result<(), String> {
        let Some((expected, questions)) = self.pending(id) else {
            return Err("These questions have already been answered".into());
        };
        if expected != key
            || answers.len() != questions.len()
            || answers.iter().any(|a| a.trim().is_empty())
        {
            return Err("Answer every question in the current round".into());
        }
        let pairs = questions
            .iter()
            .zip(answers)
            .map(|(q, a)| json!({"question":q.question,"answer":a.trim()}))
            .collect::<Vec<_>>();
        self.state = State::Reply(format!("Operator answers\n{}", Value::Array(pairs)));
        Ok(())
    }
}

impl HostState {
    pub fn conversation(&self, id: &WorkId) -> Option<&Conversation> {
        self.conversations
            .iter()
            .find_map(|(row, c)| (self.rows.get(row) == Some(id)).then_some(c))
    }

    pub fn questions(&self) -> impl Iterator<Item = (usize, String, &[AgentQuestion])> {
        self.conversations
            .iter()
            .filter_map(|(&row, conversation)| {
                let (key, questions) = conversation.pending(self.rows.get(&row)?)?;
                Some((row, key, questions))
            })
    }

    pub fn answer_questions(&mut self, key: &str, answers: &[String]) -> Result<(), String> {
        let row = self
            .questions()
            .find(|(_, id, _)| id == key)
            .ok_or("These questions are no longer pending")?
            .0;
        self.conversations
            .get_mut(&row)
            .unwrap()
            .answer(&self.rows[&row], key, answers)
    }

    /// Bind feedback to the new occurrence selected by this very transition.
    /// A normal visit to the same state never scans history for a session.
    pub fn transition(
        &mut self,
        session: &mut Session,
        event: Event,
    ) -> Result<Vec<Value>, String> {
        let execution = &session.execution;
        let revision = if let Event::Completed(id, value) = &event
            && value["choice"] == "request_changes"
            && let Some(work) = execution
                .pending()
                .iter()
                .find(|w| w.id == *id && w.src == "bruk.gate")
            && let Some(target) = work.input["revise"].as_str()
        {
            let scope = execution.conversation_scope(id)?;
            let (row, path, identity) = self
                .revision_source(execution, &scope, target)
                .ok_or("The review has no completed conversation in this scope")?;
            let note = value["note"].as_str().unwrap_or_default();
            Some((
                row,
                path,
                Conversation {
                    identity,
                    scope,
                    round: 0,
                    usage: RunUsage::default(),
                    elapsed_ms: 0,
                    state: State::Reply(format!(
                        "The operator requested changes. Revise the deliverable for review.\n{note}"
                    )),
                },
            ))
        } else {
            None
        };
        let emitted = session.apply(event)?;
        let execution = &session.execution;
        self.conversations.retain(|row, conversation| {
            matches!(conversation.state, State::Complete)
                || execution.pending().iter().any(|w| w.id == self.rows[row])
        });
        if let Some((source_row, path, conversation)) = revision {
            let work = execution
                .pending()
                .iter()
                .find(|w| w.id.path == path)
                .ok_or("Request Changes must return to the referenced conversation")?;
            if execution.conversation_scope(&work.id)? != conversation.scope
                || self.rows.values().any(|other| other == &work.id)
            {
                return Err("Request Changes cannot cross conversation scopes".into());
            }
            let provider = &conversation.identity.provider;
            // Review can return to a step completed before reassignment.
            // Start the authored step afresh, without its former conversation.
            let changed = self.accounts.as_ref().is_some_and(|accounts| {
                accounts
                    .changes
                    .iter()
                    .rev()
                    .find(|c| &c.provider == provider)
                    .is_some_and(|change| {
                        !accounts
                            .dispatches
                            .iter()
                            .skip(change.after_dispatches)
                            .any(|d| &d.provider == provider && d.row == source_row)
                    })
            });
            if !changed {
                let row = self.row(&work.id);
                self.conversations.insert(row, conversation);
            }
        }
        Ok(emitted)
    }

    fn revision_source(
        &self,
        execution: &Execution,
        scope: &Scope,
        target: &str,
    ) -> Option<(usize, factory_workflows::NodePath, Identity)> {
        let (&row, saved) = self.conversations.iter().rev().find(|(row, saved)| {
            saved.scope == *scope && self.rows[row].path.id() == Some(target)
        })?;
        let id = &self.rows[&row];
        // A later failed or abandoned visit invalidates the earlier result.
        let latest = execution
            .history()
            .iter()
            .rev()
            .find(|v| v.work.id.path == id.path)?;
        (latest.work.id == *id
            && matches!(latest.result, VisitResult::Completed(_))
            && matches!(saved.state, State::Complete))
        .then(|| (row, id.path.clone(), saved.identity.clone()))
    }
}
