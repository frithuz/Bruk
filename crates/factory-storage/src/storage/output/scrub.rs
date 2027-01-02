//! Copy on write. The old file remains indexed until the replacement
//! and all its chunk hashes are durable. Never emit unredacted scratch data.
use super::*;
use factory_secrets::SecretRedactor;
use serde_json::Value;
use std::fs::File;

const FAILED: StorageError =
    StorageError::ToolOutput("Could not scrub all tool output. Check storage and try again.");

fn read(file: &mut File, row: &rusqlite::Row<'_>) -> Result<String, StorageError> {
    let length = row.get::<_, u32>(1)? as usize;
    if length > CHUNK_BYTES {
        return Err(FAILED);
    }
    let mut bytes = vec![0; length];
    file.seek(SeekFrom::Start(index(row, 0)?))
        .map_err(|_| FAILED)?;
    file.read_exact(&mut bytes).map_err(|_| FAILED)?;
    if sha256(&bytes) != row.get::<_, String>(2)? {
        return Err(FAILED);
    }
    String::from_utf8(bytes).map_err(|_| FAILED)
}

impl ProjectDatabase {
    pub(in crate::storage) fn scrub_tool_output(
        &self,
        redactor: &SecretRedactor,
    ) -> Result<usize, StorageError> {
        self.reconcile_output()?;
        // Include the bounded suffix held for a storage pause in the
        // same stream, even if a match starts in the saved prefix.
        for (run, pending) in self.output.waiting.borrow_mut().iter_mut() {
            let project = self.conn.query_row(
                "SELECT project_id FROM workflow_runs WHERE id=?1",
                [run],
                |r| r.get::<_, i64>(0),
            )?;
            while let Some(first) = pending.writes.front() {
                self.put_output(project as ProjectId, run, first, true)
                    .map_err(|_| FAILED)?;
                pending.bytes -= first.text().len();
                pending.writes.pop_front();
            }
        }
        let files = self
            .conn
            .prepare("SELECT file_key FROM tool_outputs WHERE removed_at IS NULL AND chunks>0")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut count = 0;
        for key in files {
            if !valid_key(&key) {
                return Err(FAILED);
            }
            let new = uuid::Uuid::new_v4().simple().to_string();
            self.conn
                .execute("INSERT INTO tool_removals VALUES(?1)", [&new])?;
            let result = self.in_transaction(|| self.scrub_result(&key, &new, redactor));
            self.reconcile_output()?;
            count += usize::from(result?);
        }
        Ok(count)
    }

    fn scrub_result(
        &self,
        old: &str,
        new: &str,
        redactor: &SecretRedactor,
    ) -> Result<bool, StorageError> {
        let (run, entry, original): (String, String, i64) = self.conn.query_row(
            "SELECT run_id,entry,chunks FROM tool_outputs WHERE file_key=?1 AND removed_at IS NULL
             AND EXISTS(SELECT 1 FROM tool_removals WHERE file_key=?2)",
            [old, new],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let dir = self.existing_output_dir()?.ok_or(FAILED)?;
        if !dir.try_lock_for_cleanup().map_err(|_| FAILED)? {
            return Err(FAILED);
        }
        let mut file = dir.result_file(old, false, false).map_err(|_| FAILED)?;
        let mut output = dir.create_result(new).map_err(|_| FAILED)?;
        let mut chunks = self.conn.prepare(
            "SELECT offset,length,digest,seq,stream,generation,observed FROM tool_chunks
            WHERE run_id=?1 AND entry=?2 AND seq>0 ORDER BY seq",
        )?;
        let mut later = self.conn.prepare(
            "SELECT offset,length,digest FROM tool_chunks
            WHERE run_id=?1 AND entry=?2 AND seq>?3 AND stream=?4 AND generation=?5 ORDER BY seq",
        )?;
        let mut rows = chunks.query(params![run, entry])?;
        let mut consumed = BTreeMap::<String, (i64, usize)>::new();
        let mut changed = false;
        let mut offset = 0i64;
        let mut seq = 0i64;
        let mut seen = 0i64;
        while let Some(row) = rows.next()? {
            let mut text = read(&mut file, row)?;
            let n: i64 = row.get(3)?;
            seen += 1;
            if seen != n {
                return Err(FAILED);
            }
            let stream: String = row.get(4)?;
            let generation: i64 = row.get(5)?;
            let observed: i64 = row.get(6)?;
            let (prior, skip) = consumed.entry(stream.clone()).or_default();
            if generation != *prior {
                *skip = 0;
                *prior = generation;
            }
            let cut = (*skip).min(text.len());
            if !text.is_char_boundary(cut) {
                return Err(FAILED);
            }
            text.drain(..cut);
            *skip -= cut;
            let mut following = String::new();
            if redactor.needs_lookahead(&text, "") {
                let mut next = later.query(params![run, entry, n, stream, generation])?;
                while following.len() < redactor.max_pattern_len() {
                    let Some(more) = next.next()? else { break };
                    following.push_str(&read(&mut file, more)?);
                }
            }
            *skip += redactor.redact_record(&mut text, &following);
            changed |= sha256(text.as_bytes()) != row.get::<_, String>(2)?;
            // Negative numbers stage the new index alongside the old one.
            let mut rest = text.as_str();
            loop {
                let end = rest.floor_char_boundary(rest.len().min(CHUNK_BYTES));
                let (body, tail) = rest.split_at(end);
                seq += 1;
                output.write_all(body.as_bytes()).map_err(|_| FAILED)?;
                self.conn.execute(
                    "INSERT INTO tool_chunks(run_id,entry,seq,stream,generation,offset,length,digest,observed)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                    params![run,entry,-seq,stream,generation,offset,end as i64,sha256(body.as_bytes()),observed],
                )?;
                offset += end as i64;
                if tail.is_empty() {
                    break;
                }
                rest = tail;
            }
        }
        if seen != original {
            return Err(FAILED);
        }
        if !changed {
            self.conn.execute(
                "DELETE FROM tool_chunks WHERE run_id=?1 AND entry=?2 AND seq<0",
                params![run, entry],
            )?;
            return Ok(false);
        }
        output
            .sync_all()
            .and_then(|()| dir.sync())
            .map_err(|_| FAILED)?;
        self.conn.execute(
            "DELETE FROM tool_chunks WHERE run_id=?1 AND entry=?2 AND seq>0",
            params![run, entry],
        )?;
        self.conn.execute(
            "UPDATE tool_chunks SET seq=-seq WHERE run_id=?1 AND entry=?2",
            params![run, entry],
        )?;
        self.conn.execute(
            "UPDATE tool_outputs SET file_key=?2,bytes=?3,chunks=?4,extra=extra+?5,
            expected=expected+?5,version=version+1 WHERE file_key=?1",
            params![old, new, offset, seq, seq - original],
        )?;
        self.conn
            .execute("DELETE FROM tool_removals WHERE file_key=?1", [new])?;
        Ok(true)
    }
}

/// Context rows belong to both sides of a patch. Redact each original
/// side before changing either, so a deletion between two added lines
/// cannot hide a match. Preserve the coordinates of the remaining lines.
fn scrub_patch(rows: &mut [Value], redactor: &SecretRedactor) {
    let mut replacements = BTreeMap::new();
    for side in ["old", "new"] {
        let mut text = String::new();
        let mut indices = Vec::new();
        let mut last = None;
        let flush = |text: &mut String,
                     indices: &mut Vec<usize>,
                     replacements: &mut BTreeMap<usize, String>| {
            let safe = redactor.redact_lines(text);
            if safe != *text {
                for (i, line) in indices
                    .iter()
                    .zip(safe.split_inclusive('\n').chain(std::iter::repeat("")))
                {
                    if rows[*i]["text"].as_str() != Some(line) {
                        replacements.insert(*i, line.to_owned());
                    }
                }
            }
            indices.clear();
            text.clear();
        };
        for (i, row) in rows.iter().enumerate() {
            let (Some(n), Some(line)) = (row[side].as_u64(), row["text"].as_str()) else {
                continue;
            };
            if last != Some(n) {
                flush(&mut text, &mut indices, &mut replacements);
            }
            last = n.checked_add(1);
            text.push_str(line);
            indices.push(i);
        }
        flush(&mut text, &mut indices, &mut replacements);
    }
    for (i, line) in replacements {
        rows[i]["text"] = Value::String(line);
    }
}

pub(in crate::storage) fn scrub_display(value: &mut Value, redactor: &SecretRedactor) {
    for path in ["/facts/changes/patches", "/fact/update/patches"] {
        if let Some(map) = value.pointer_mut(path).and_then(Value::as_object_mut) {
            for rows in map.values_mut().filter_map(Value::as_array_mut) {
                scrub_patch(rows, redactor);
            }
        }
    }
    redactor.redact_json_value(value);
}
