//! Review drafts are local, private and disposable. Accepted notes are
//! recorded by the workflow itself. Discard drafts in the transaction
//! that closes an occurrence, even when another window answers it.
use super::{ProjectDatabase, StorageError};
use factory_secrets::SecretRedactor;
use factory_workflow_runtime::journal::Journal;
use factory_workflows::{
    RunStepStatus,
    run_description::review::{Draft, DraftKey},
};
use rusqlite::params;

fn pending(journal: &Journal, gate: &str) -> bool {
    let point = journal.checkpoint();
    !journal.phase().is_terminal()
        && !point.host().gate_answers.contains_key(gate)
        && point
            .state()
            .snapshot
            .history()
            .iter()
            .any(|v| v.ended_ms.is_none() && v.work.gate_id().as_deref() == Some(gate))
}

impl ProjectDatabase {
    pub(super) fn keep_review_drafts(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS review_drafts(
                run_id TEXT NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
                gate TEXT NOT NULL,
                seal TEXT NOT NULL,
                draft TEXT NOT NULL,
                PRIMARY KEY(run_id,gate)
            );
            CREATE TRIGGER IF NOT EXISTS discard_finished_drafts AFTER UPDATE OF status ON workflow_runs
            WHEN NEW.status IN ('\"failed\"','\"stopped\"','\"succeeded\"')
            BEGIN DELETE FROM review_drafts WHERE run_id=NEW.id; END;"
        )?;
        Ok(())
    }

    pub(super) fn remove_review_draft(&self, run: &str, gate: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM review_drafts WHERE run_id=?1 AND gate=?2",
            params![run, gate],
        )?;
        Ok(())
    }

    pub(super) fn close_review_drafts(&self, journal: &Journal) -> Result<(), StorageError> {
        let id = journal.run_id();
        let gates = self
            .conn
            .prepare_cached("SELECT gate FROM review_drafts WHERE run_id=?1")?
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for gate in gates {
            if !pending(journal, &gate) {
                self.remove_review_draft(id, &gate)?;
            }
        }
        Ok(())
    }

    fn open_review(&self, key: &DraftKey) -> Result<bool, StorageError> {
        if let Some(journal) = self.workflow_journal(key.project, &key.run)? {
            let seals = &journal.checkpoint().host().review_seals;
            return Ok(pending(&journal, &key.gate)
                && seals
                    .get(&key.gate)
                    .is_none_or(|s| Some(s) == key.seal.as_ref()));
        }
        // Older saved runs may have a held gate and no machine journal.
        let Some(run) = self.get_workflow_run_by_id(&key.run)? else {
            return Ok(false);
        };
        if run.project_id != key.project
            || run.status.is_terminal()
            || run
                .view
                .facts
                .changes
                .gates
                .get(&key.gate)
                .map(|s| s.seal())
                != key.seal
            || !run.view.steps.iter().any(|s| {
                s.gate_id.as_ref() == Some(&key.gate) && s.status == RunStepStatus::NeedsApproval
            })
        {
            return Ok(false);
        }
        Ok(!self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_runs r, json_each(r.hold_json,'$.resume.gate_answers') a
             WHERE r.id=?1 AND a.key=?2)",params![key.run,key.gate],|r|r.get::<_,bool>(0)
        )?)
    }

    /// Check a late worker against the current decision in the same
    /// writer transaction. A stopped or answered gate cannot be revived.
    pub fn save_review_draft(
        &self,
        key: &DraftKey,
        draft: &Draft,
        redactor: &SecretRedactor,
    ) -> Result<bool, StorageError> {
        let safe = draft.redacted(redactor);
        self.in_transaction(|| {
            if !self.open_review(key)? {
                return Ok(false);
            }
            if safe.general.trim().is_empty() && safe.notes.is_empty() {
                self.remove_review_draft(&key.run, &key.gate)?;
                return Ok(true);
            }
            let changed = self.conn.execute(
                "INSERT INTO review_drafts(run_id,gate,seal,draft)
                 SELECT id,?3,?4,?5 FROM workflow_runs WHERE id=?1 AND project_id=?2
                 ON CONFLICT(run_id,gate) DO UPDATE SET draft=excluded.draft
                 WHERE review_drafts.seal=excluded.seal",
                params![
                    key.run,
                    key.project as i64,
                    key.gate,
                    serde_json::to_string(&key.seal)?,
                    serde_json::to_string(&safe)?
                ],
            )?;
            Ok(changed == 1)
        })
    }

    pub fn review_drafts(&self) -> Result<Vec<(DraftKey, Draft)>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT r.project_id,d.run_id,d.gate,d.seal,d.draft FROM review_drafts d
             JOIN workflow_runs r ON r.id=d.run_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        let mut loaded = vec![];
        for row in rows {
            let (project, run, gate, seal, draft) = row?;
            let key = DraftKey {
                project: project as u64,
                run,
                gate,
                seal: serde_json::from_str(&seal)?,
            };
            if self.open_review(&key)? {
                loaded.push((key, serde_json::from_str(&draft)?));
            }
        }
        Ok(loaded)
    }

    pub(super) fn scrub_review_drafts(
        &self,
        redactor: &SecretRedactor,
    ) -> Result<usize, StorageError> {
        let rows = self
            .conn
            .prepare("SELECT rowid,draft FROM review_drafts")?
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut changed = 0;
        for (row, raw) in rows {
            let draft: Draft = serde_json::from_str(&raw)?;
            let safe = draft.redacted(redactor);
            if safe != draft {
                changed += self.conn.execute(
                    "UPDATE review_drafts SET draft=?2 WHERE rowid=?1",
                    params![row, serde_json::to_string(&safe)?],
                )?;
            }
        }
        Ok(changed)
    }
}
