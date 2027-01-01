use super::*;
use factory_workflow_runtime::conversation::{Conversation, State};

impl Driver<'_> {
    pub(super) fn waiting_for_answer(&self, id: &WorkId) -> bool {
        self.host
            .conversation(id)
            .is_some_and(|c| matches!(c.state, State::Waiting(_)))
    }

    fn question_event(&self, row: usize) -> RunnerEvent {
        let turn = &self.host.conversations[&row];
        let work = self
            .session
            .execution
            .pending()
            .iter()
            .find(|w| w.id == self.host.rows[&row])
            .expect("pending conversation");
        let (id, questions) = turn.pending(&work.id).expect("pending questions");
        RunnerEvent::QuestionsRequested {
            id,
            step_index: row,
            node_path: work.id.path.clone(),
            step_title: self.title(work),
            provider: turn.identity.provider.clone(),
            questions: questions.to_vec(),
            usage: turn.usage.clone(),
            elapsed_ms: turn.elapsed_ms,
        }
    }

    fn publish_questions(&self, event: RunnerEvent) {
        if let RunnerEvent::QuestionsRequested {
            ref id,
            ref questions,
            step_index,
            ..
        } = event
        {
            self.env
                .control
                .shared
                .questions
                .lock()
                .expect("questions")
                .insert(
                    id.clone(),
                    QuestionSlot {
                        row: step_index,
                        count: questions.len(),
                        answers: None,
                    },
                );
            let _ = self.live.send(event);
        }
    }

    pub(super) fn restore_questions(&self) {
        for (row, _, _) in self.host.questions() {
            self.publish_questions(self.question_event(row));
        }
    }

    pub(super) fn accept_answers(&mut self) -> Result<(), String> {
        if self.host.conversations.is_empty() {
            return Ok(());
        }
        let mut receipts = Vec::new();
        {
            let slots = self.env.control.shared.questions.lock().expect("questions");
            for (id, slot) in slots.iter() {
                let Some(answers) = &slot.answers else {
                    continue;
                };
                let answers = answers
                    .iter()
                    .map(|a| self.env.redactor.redact(a))
                    .collect::<Vec<_>>();
                self.host.answer_questions(id, &answers)?;
                receipts.push(RunnerEvent::AnswersSaved {
                    id: id.clone(),
                    step_index: slot.row,
                    node_path: self.host.rows[&slot.row].path.clone(),
                });
            }
        }
        if !receipts.is_empty() {
            // Keep claims exclusive during the write, without holding the
            // control lock across storage. Publish only after the commit.
            for receipt in &receipts {
                self.record_question_time(receipt)?;
                self.batch
                    .push(receipt.to_history_json().map_err(|e| e.to_string())?);
            }
            self.save(Phase::Running)?;
            let mut slots = self.env.control.shared.questions.lock().expect("questions");
            for receipt in receipts {
                if let RunnerEvent::AnswersSaved { id, .. } = &receipt {
                    slots.remove(id);
                }
                let _ = self.live.send(receipt);
            }
        }
        Ok(())
    }

    fn record_question_time(&mut self, event: &RunnerEvent) -> Result<(), String> {
        if let Some(fact) = self
            .recording
            .observe(&self.host.rows, self.env.tx.now(), event)
        {
            self.batch
                .push(fact.to_history_json().map_err(|e| e.to_string())?);
            self.after_commit.push(fact);
        }
        Ok(())
    }

    pub(super) fn record_turn(
        &mut self,
        work: &Work,
        row: usize,
        turn: steps::ConversationTurn,
    ) -> Result<bool, String> {
        let waiting = !turn.questions.is_empty();
        let round = self.host.conversations.get(&row).map_or(1, |c| c.round + 1);
        self.host.conversations.insert(
            row,
            Conversation {
                identity: turn.identity,
                scope: self.session.execution.conversation_scope(&work.id)?,
                round,
                state: if waiting {
                    State::Waiting(turn.questions)
                } else {
                    State::Complete
                },
                usage: turn.usage,
                elapsed_ms: turn.elapsed_ms,
            },
        );
        if waiting {
            self.env.secrets_cache.clear_and_zeroize();
            self.lanes.stopped(&work.id);
            self.journal.undispatched(&work.id);
            self.flush_events()?;
            let event = self.question_event(row);
            self.record_question_time(&event)?;
            self.batch
                .push(event.to_history_json().map_err(|e| e.to_string())?);
            self.save(Phase::Running)?;
            self.publish_questions(event);
        }
        Ok(waiting)
    }

    // Session loss is terminal even with an authored onError handler, a
    // pending operator pause, or a prior eligible shell failure.
    pub(super) fn lost_conversation(&mut self, row: usize, reason: String) -> Result<(), String> {
        let message = self.env.redactor.redact(&reason);
        let path = self.host.rows[&row].path.clone();
        let _ = self.env.tx.send(RunnerEvent::TranscriptAppended {
            step_index: row,
            node_path: path.clone(),
            entry: StepTranscriptEntry::Notice {
                record: None,
                message: message.clone(),
            },
        });
        let _ = self.env.tx.send(RunnerEvent::StepStatusChanged {
            step_index: row,
            node_path: path,
            planned: None,
            status: RunStepStatus::Failed,
            output_preview: message.clone(),
        });
        self.fatal = Some(message);
        self.failed_step_index = Some(row);
        self.host.buffered.clear();
        // Both unanswered rounds and replies waiting for a worker slot
        // have no worker to report their cancellation.
        for (&sibling, turn) in &self.host.conversations {
            let id = &self.host.rows[&sibling];
            if sibling != row
                && !matches!(turn.state, State::Complete)
                && !self.running.contains_key(id)
                && self.active(id)
            {
                let _ = self.env.tx.send(history::stopped(sibling, id.path.clone()));
            }
        }
        self.host.conversations.clear();
        self.env
            .control
            .shared
            .questions
            .lock()
            .expect("questions")
            .clear();
        self.session.abort()
    }
}
