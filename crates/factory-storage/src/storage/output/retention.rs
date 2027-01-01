//! Keep the decision durable before unlinking. The queue also owns files
//! orphaned by a cascade or a crash during a replacement.
use super::*;

pub(super) const UNAVAILABLE: StorageError =
    StorageError::ToolOutput("Some tool output could not be removed. Check storage and try again.");

impl ProjectDatabase {
    pub(in crate::storage) fn keep_output_retention(&self) -> Result<(), StorageError> {
        // Expansion of a redaction can split a stored chunk. Producers
        // keep numbering the original stream across a scrub and Retry.
        self.add_column_if_missing("tool_outputs", "extra", "INTEGER NOT NULL DEFAULT 0")?;
        self.conn.execute_batch(
            r#"CREATE TABLE IF NOT EXISTS tool_removals(file_key TEXT PRIMARY KEY NOT NULL);
            CREATE TRIGGER IF NOT EXISTS drop_tool_file AFTER DELETE ON tool_outputs BEGIN
                INSERT OR IGNORE INTO tool_removals VALUES (OLD.file_key);
            END;
            CREATE TRIGGER IF NOT EXISTS retire_tool_file AFTER UPDATE OF removed_at,file_key ON tool_outputs
            WHEN (OLD.removed_at IS NULL AND NEW.removed_at IS NOT NULL) OR OLD.file_key<>NEW.file_key BEGIN
                INSERT OR IGNORE INTO tool_removals VALUES (OLD.file_key);
            END;
            CREATE INDEX IF NOT EXISTS output_ends ON workflow_runs(finished_at,status);
            -- Only a failed step's retry record can survive an end. An
            -- unrecognized hold or a still-live journal protects the run,
            -- even if a stale projection has a terminal status and end time.
            CREATE VIEW IF NOT EXISTS ended_runs AS
            SELECT r.id,r.project_id,r.finished_at,r.status,r.run_number,r.workflow_name
            FROM workflow_runs r LEFT JOIN workflow_journals j ON j.run_id=r.id
            WHERE r.status IN ('"succeeded"','"failed"','"stopped"')
              AND (r.hold_json IS NULL OR (r.status='"failed"' AND
                CASE WHEN json_valid(r.hold_json)
                  THEN json_extract(r.hold_json,'$.resume.failed_step') IN ('shell_command','comment_on_issue')
                  ELSE 0 END))
              AND (j.run_id IS NULL OR (j.terminal=1 AND j.project_id=r.project_id));"#,
        )?;
        Ok(())
    }

    pub(in crate::storage) fn output_ended(
        &self,
        project: ProjectId,
        run: &str,
    ) -> rusqlite::Result<bool> {
        self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM ended_runs WHERE project_id=?1 AND id=?2)",
            params![project as i64, run],
            |row| row.get(0),
        )
    }

    pub(super) fn existing_output_dir(&self) -> Result<Option<Directory>, StorageError> {
        let path = match self.path() {
            Some(path) => path.parent().ok_or(UNAVAILABLE)?.join("tool-output"),
            None => {
                let Some(path) = self
                    .output
                    .temp
                    .borrow()
                    .as_ref()
                    .map(|t| t.path().to_owned())
                else {
                    return Ok(None);
                };
                path
            }
        };
        match Directory::open(&path) {
            Ok(dir) => Ok(Some(dir)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(UNAVAILABLE),
        }
    }

    pub(in crate::storage) fn reconcile_output(&self) -> Result<(), StorageError> {
        self.in_transaction(|| {
            let mut waiting = self.output.waiting.borrow_mut();
            let mut stale = vec![];
            for run in waiting.keys() {
                if !self.conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM workflow_runs WHERE id=?1
                     AND NOT EXISTS(SELECT 1 FROM ended_runs WHERE id=?1))", [run], |r| r.get::<_,bool>(0),
                )? { stale.push(run.clone()); }
            }
            for run in stale { waiting.remove(&run); }
            let keys = self.conn.prepare(
                "SELECT file_key FROM tool_removals t WHERE NOT EXISTS (
                    SELECT 1 FROM tool_outputs o WHERE o.file_key=t.file_key AND o.removed_at IS NULL)"
            )?.query_map([],|r|r.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>()?;
            if keys.is_empty() { return Ok(()); }
            if let Some(dir) = self.existing_output_dir()? {
                if !dir.try_lock_for_cleanup().map_err(|_|UNAVAILABLE)? { return Err(UNAVAILABLE); }
                for key in &keys {
                    if !valid_key(key) { return Err(UNAVAILABLE); }
                    match dir.result_file(key,false,false) {
                        Ok(file) => {
                            drop(file);
                            dir.remove(key).map_err(|_|UNAVAILABLE)?;
                        }
                        Err(e) if e.kind()==io::ErrorKind::NotFound => (),
                        Err(_) => return Err(UNAVAILABLE),
                    }
                }
                dir.sync().map_err(|_|UNAVAILABLE)?;
            }
            // On a full disk we first commit a single receipt and
            // reclaim its file before touching the larger chunk index.
            self.conn.execute("DELETE FROM tool_chunks WHERE (run_id,entry) IN
                (SELECT run_id,entry FROM tool_outputs WHERE removed_at IS NOT NULL
                 AND file_key IN (SELECT file_key FROM tool_removals))",[])?;
            let mut remove = self.conn.prepare("DELETE FROM tool_removals WHERE file_key=?1")?;
            for key in keys { remove.execute([key])?; }
            Ok(())
        })
    }

    /// Keep a small receipt for each result. The seal, checkpoint,
    /// previews, final patches and pending reviews never depend on chunks.
    pub(super) fn retire_output(
        &self,
        run: &str,
        now: i64,
        days: Option<u32>,
    ) -> Result<usize, StorageError> {
        let count = self.conn.execute(
            "UPDATE tool_outputs SET removed_at=?2, expired_after=?3, version=version+1,bytes=0,chunks=0
            WHERE run_id=?1 AND removed_at IS NULL", params![run,now,days],
        )?;
        self.conn
            .execute("DELETE FROM tool_chunks WHERE run_id=?1", [run])?;
        Ok(count)
    }

    /// Run from the open profile on startup, hourly and on a retention change.
    pub fn sweep_tool_output(&self, now: i64) -> Result<usize, StorageError> {
        let removed = self.in_transaction(|| {
            let days = self
                .load_preferences()?
                .unwrap_or_default()
                .advanced
                .log_retention_days
                .max(1);
            let cutoff = now.saturating_sub(i64::from(days) * 86_400);
            let due = self
                .conn
                .prepare(
                    "SELECT id FROM ended_runs r WHERE finished_at<=?1 AND EXISTS(
                 SELECT 1 FROM tool_outputs WHERE run_id=r.id AND removed_at IS NULL)",
                )?
                .query_map([cutoff], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let mut count = 0;
            for run in due {
                count += self.retire_output(&run, now, Some(days))?;
            }
            Ok(count)
        })?;
        self.reconcile_output()?;
        Ok(removed)
    }

    /// Called while holding the profile lock immediately before closing for reset.
    pub fn delete_tool_output_for_reset(&self) -> Result<(), StorageError> {
        self.conn.execute("DELETE FROM tool_outputs", [])?;
        self.output.waiting.borrow_mut().clear();
        self.release_cleanup_space()?;
        self.reconcile_output()
    }
}
