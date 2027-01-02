//! The profile journal indexes redacted chunks in opaque, private files.
//! Only the checkpoint containing a seal can make a result complete. If
//! the process dies between a file sync and its index commit, unindexed
//! bytes are invisible. Removing a file returns its space without VACUUM.
use super::{ProjectDatabase, ProjectId, StorageError};
use factory_workflow_runtime::{artifact::Directory, audit::sha256};
use factory_workflows::{
    output::{CHUNK_BYTES, Chunk, Cursor, Failure, Page, Part, Seal, Sink, State, Stream},
    transcript::EntryId,
};
use rusqlite::{OptionalExtension, params};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{Arc, Mutex},
};

mod cleanup;
pub use cleanup::{OutputRemoval, OutputUsage};
mod retention;
pub(super) mod scrub;

const MAX_PENDING: usize = 4 * 1024 * 1024;
const MAX_WRITES: usize = 1024;
const PAGE_PARTS: usize = 4;

#[derive(Default)]
pub(super) struct Buffers {
    has_reserve: std::cell::Cell<bool>,
    temp: RefCell<Option<tempfile::TempDir>>,
    waiting: RefCell<BTreeMap<String, Pending>>,
}

#[derive(Default)]
struct Pending {
    reason: Option<Failure>,
    bytes: usize,
    writes: VecDeque<Chunk>,
}

impl Pending {
    fn keep(&mut self, chunk: Chunk, reason: Failure) -> Failure {
        if self.reason == Some(Failure::Lost)
            || self.bytes + chunk.text().len() > MAX_PENDING
            || self.writes.len() >= MAX_WRITES
        {
            self.reason = Some(Failure::Lost);
            return Failure::Lost;
        }
        self.bytes += chunk.text().len();
        self.writes.push_back(chunk);
        self.reason = Some(reason);
        reason
    }
}

pub(super) struct Results {
    db: Arc<Mutex<ProjectDatabase>>,
    project: ProjectId,
}

impl Results {
    pub fn new(db: Arc<Mutex<ProjectDatabase>>, project: ProjectId) -> Self {
        Self { db, project }
    }
}

impl Sink for Results {
    fn write(&self, run: &str, chunk: Chunk) -> Result<(), Failure> {
        let db = self.db.lock().map_err(|_| Failure::Lost)?;
        if let Some(pending) = db.output.waiting.borrow_mut().get_mut(run) {
            return Err(pending.keep(chunk, pending.reason.unwrap_or(Failure::Unavailable)));
        }
        match db.put_output(self.project, run, &chunk, false) {
            Ok(()) => Ok(()),
            Err(Failure::Lost) => Err(Failure::Lost),
            Err(reason) => Err(db
                .output
                .waiting
                .borrow_mut()
                .entry(run.to_owned())
                .or_default()
                .keep(chunk, reason)),
        }
    }

    fn retry(&self, run: &str) -> Result<(), Failure> {
        // Release the profile between chunks, including on slow storage.
        loop {
            let db = self.db.lock().map_err(|_| Failure::Unavailable)?;
            let next = db
                .output
                .waiting
                .borrow()
                .get(run)
                .and_then(|p| p.writes.front().cloned());
            let Some(chunk) = next else {
                db.output.waiting.borrow_mut().remove(run);
                return db.probe_output(self.project, run);
            };
            db.put_output(self.project, run, &chunk, true)?;
            if let Some(pending) = db.output.waiting.borrow_mut().get_mut(run) {
                pending.writes.pop_front();
                pending.bytes -= chunk.text().len();
            }
        }
    }
}

fn sql_error(e: rusqlite::Error) -> Failure {
    if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) {
        Failure::DiskFull
    } else {
        Failure::Unavailable
    }
}
fn file_error(e: io::Error) -> Failure {
    if e.kind() == io::ErrorKind::StorageFull {
        Failure::DiskFull
    } else {
        Failure::Unavailable
    }
}

impl ProjectDatabase {
    pub(super) fn keep_tool_output(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS tool_outputs(
                run_id TEXT NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
                entry TEXT NOT NULL,
                file_key TEXT UNIQUE NOT NULL DEFAULT (lower(hex(randomblob(16)))),
                bytes INTEGER NOT NULL DEFAULT 0,
                chunks INTEGER NOT NULL DEFAULT 0,
                version INTEGER NOT NULL DEFAULT 0,
                expected INTEGER,
                complete INTEGER NOT NULL DEFAULT 0,
                removed_at INTEGER,
                expired_after INTEGER,
                PRIMARY KEY(run_id,entry)
            );
            CREATE TABLE IF NOT EXISTS tool_chunks(
                run_id TEXT NOT NULL,
                entry TEXT NOT NULL,
                seq INTEGER NOT NULL,
                stream TEXT NOT NULL,
                generation INTEGER NOT NULL,
                offset INTEGER NOT NULL,
                length INTEGER NOT NULL,
                digest TEXT NOT NULL,
                PRIMARY KEY(run_id,entry,seq),
                FOREIGN KEY(run_id,entry) REFERENCES tool_outputs(run_id,entry) ON DELETE CASCADE
            ) WITHOUT ROWID;
            CREATE INDEX IF NOT EXISTS tool_streams ON tool_chunks(run_id,entry,stream,generation);"
        )?;
        Ok(())
    }

    // Existing chunks retain their recorded sequence. A later reader
    // can merge new streams in receipt order, even if the redactor
    // released their safe bytes to disk in a different order.
    pub(super) fn keep_output_order(&self) -> Result<(), StorageError> {
        self.add_column_if_missing("tool_chunks", "observed", "INTEGER NOT NULL DEFAULT 0")?;
        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS output_order ON tool_chunks(run_id,entry,observed,seq);",
        )?;
        Ok(())
    }

    fn result_dir(&self, project: ProjectId) -> Result<Directory, Failure> {
        let Some(path) = self.path() else {
            let mut temp = self.output.temp.borrow_mut();
            if temp.is_none() {
                *temp = Some(tempfile::tempdir().map_err(file_error)?);
            }
            return Directory::open(temp.as_ref().unwrap().path()).map_err(file_error);
        };
        let parent = path.parent().ok_or(Failure::Unavailable)?;
        let path = parent.join("tool-output");
        let root: String = self
            .conn
            .query_row(
                "SELECT root_path FROM projects WHERE id=?1",
                [project as i64],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let directory = match Directory::open(&path) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let parent = Directory::open(parent).map_err(file_error)?;
                let dir = parent
                    .create_private_dir("tool-output")
                    .map_err(file_error)?;
                parent.sync().map_err(file_error)?;
                dir
            }
            Err(e) => return Err(file_error(e)),
        };
        if let Ok(checkout) = std::fs::canonicalize(root)
            && path
                .canonicalize()
                .map_err(file_error)?
                .starts_with(checkout)
        {
            return Err(Failure::Unavailable);
        }
        Ok(directory)
    }

    fn probe_output(&self, project: ProjectId, run: &str) -> Result<(), Failure> {
        let dir = self.result_dir(project)?;
        let name = uuid::Uuid::new_v4().simple().to_string();
        let mut probe = dir.result_file(&name, true, true).map_err(file_error)?;
        let check = probe.write_all(&[0; 4096]).and_then(|_| probe.sync_data());
        drop(probe);
        dir.remove(&name).map_err(file_error)?;
        check.map_err(file_error)?;
        let row = self
            .conn
            .execute(
                "UPDATE tool_outputs SET version=version+1 WHERE rowid=(
            SELECT o.rowid FROM tool_outputs o JOIN workflow_runs r ON r.id=o.run_id
            WHERE r.project_id=?1 AND r.id=?2 AND o.removed_at IS NULL LIMIT 1)",
                params![project as i64, run],
            )
            .map_err(sql_error)?;
        if row == 0 && !self.has_output_owner(project, run)? {
            return Err(Failure::Lost);
        }
        Ok(())
    }

    pub(super) fn has_output_owner(&self, project: ProjectId, run: &str) -> Result<bool, Failure> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM workflow_runs WHERE project_id=?1 AND id=?2)",
                params![project as i64, run],
                |r| r.get(0),
            )
            .map_err(sql_error)
    }

    fn reserve_output(
        &self,
        project: ProjectId,
        run: &str,
        entry: &str,
    ) -> Result<(), rusqlite::Error> {
        self.conn.execute(
            "INSERT OR IGNORE INTO tool_outputs(run_id,entry)
            SELECT id,?3 FROM workflow_runs WHERE project_id=?1 AND id=?2",
            params![project as i64, run, entry],
        )?;
        Ok(())
    }

    fn put_output(
        &self,
        project: ProjectId,
        run: &str,
        part: &Chunk,
        retry: bool,
    ) -> Result<(), Failure> {
        if self
            .output_ended(project, run)
            .map_err(|_| Failure::Unavailable)?
        {
            return Err(Failure::Lost);
        }
        let entry = part.entry.to_string();
        if part.sequence == 1 {
            // Reserve the file name before creating the file. An interrupted
            // write remains associated with its owner for cleanup.
            self.reserve_output(project, run, &entry)
                .map_err(sql_error)?;
            if !self.output.has_reserve.get() && self.has_output_owner(project, run)? {
                self.output
                    .has_reserve
                    .set(self.reserve_cleanup_space().is_ok());
            }
        }
        let tx = self.conn.unchecked_transaction().map_err(sql_error)?;
        let (key, bytes, count, expected,extra): (String, u64, u64, Option<u64>, u64) = tx.query_row(
            "SELECT file_key,bytes,chunks,expected,extra FROM tool_outputs o
             JOIN workflow_runs r ON r.id=o.run_id WHERE r.project_id=?1 AND o.run_id=?2 AND entry=?3 AND removed_at IS NULL",
            params![project as i64, run, entry],
            |row| Ok((
                row.get(0)?, index(row, 1)?, index(row, 2)?,
                row.get::<_, Option<i64>>(3)?.map(|n| n as u64), index(row,4)?,
            )),
        ).optional().map_err(sql_error)?.ok_or(Failure::Lost)?;
        let body = part.text().as_bytes();
        let digest = sha256(body);
        let stream = serde_json::to_string(&part.stream).map_err(|_| Failure::Lost)?;
        let sequence = part.sequence.checked_add(extra).ok_or(Failure::Lost)?;
        if count >= sequence {
            let same: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM tool_chunks WHERE
                run_id=?1 AND entry=?2 AND seq=?3 AND stream=?4 AND generation=?5 AND digest=?6 AND observed=?7)",
                    params![
                        run,
                        entry,
                        sequence as i64,
                        stream,
                        part.generation as i64,
                        digest,
                        part.observed as i64
                    ],
                    |r| r.get(0),
                )
                .map_err(sql_error)?;
            return if same { Ok(()) } else { Err(Failure::Lost) };
        }
        if sequence != count + 1
            || expected.is_some_and(|n| !retry || n < sequence)
            || !valid_key(&key)
        {
            return Err(Failure::Lost);
        }
        let dir = self.result_dir(project)?;
        dir.lock_for_access().map_err(file_error)?;
        let mut file = dir
            .result_file(&key, true, bytes == 0)
            .map_err(file_error)?;
        if file.metadata().map_err(file_error)?.len() < bytes {
            return Err(Failure::Lost);
        }
        file.seek(SeekFrom::Start(bytes)).map_err(file_error)?;
        file.write_all(body).map_err(file_error)?;
        // Discard an unindexed tail after an interrupted write.
        file.set_len(bytes + body.len() as u64)
            .map_err(file_error)?;
        file.sync_data().map_err(file_error)?;
        tx.execute(
            "INSERT INTO tool_chunks(run_id,entry,seq,stream,generation,offset,length,digest,observed)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                run,
                entry,
                sequence as i64,
                stream,
                part.generation as i64,
                bytes as i64,
                body.len() as i64,
                digest,
                part.observed as i64
            ],
        )
        .map_err(sql_error)?;
        tx.execute("UPDATE tool_outputs SET bytes=bytes+?3,chunks=chunks+1,version=version+1 WHERE run_id=?1 AND entry=?2",
            params![run,entry,body.len() as i64]).map_err(sql_error)?;
        tx.commit().map_err(sql_error)
    }

    pub(super) fn confirm_output(
        &self,
        run: &str,
        project: ProjectId,
        events: &[String],
    ) -> Result<(), StorageError> {
        #[derive(serde::Deserialize)]
        struct Recorded {
            fact: factory_workflows::run_facts::RunFact,
        }
        for json in events.iter().filter(|s| s.contains("\"output_v1\"")) {
            let Ok(Recorded {
                fact: factory_workflows::run_facts::RunFact::OutputV1 { seal },
            }) = serde_json::from_str::<Recorded>(json)
            else {
                continue;
            };
            self.seal_output(project, run, seal)?;
        }
        Ok(())
    }

    fn seal_output(&self, project: ProjectId, run: &str, seal: Seal) -> Result<(), StorageError> {
        let entry = seal.entry.to_string();
        self.reserve_output(project, run, &entry)?;
        self.conn.execute(
            "UPDATE tool_outputs SET expected=?3+extra,complete=?4,version=version+1
            WHERE run_id=?1 AND entry=?2 AND expected IS NULL AND removed_at IS NULL
            AND EXISTS(SELECT 1 FROM workflow_runs WHERE id=?1 AND project_id=?5)",
            params![run, entry, seal.count as i64, seal.complete, project as i64],
        )?;
        Ok(())
    }

    /// One bounded read. Call on a worker and use the returned cursor to
    /// continue. Superseded snapshots never appear in a page or copy.
    pub fn tool_output(
        &self,
        project: ProjectId,
        run: &str,
        entry: EntryId,
        cursor: Option<Cursor>,
    ) -> Page {
        self.read_output(project, run, entry, cursor)
            .unwrap_or_else(|_| Page::empty(State::Unreadable))
    }

    fn read_output(
        &self,
        project: ProjectId,
        run: &str,
        entry: EntryId,
        cursor: Option<Cursor>,
    ) -> Result<Page, Failure> {
        let entry = entry.to_string();
        let Some((file, version, count, expected, complete, removed, expired)) = self.conn.query_row(
            "SELECT file_key,version,chunks,expected,complete,removed_at,expired_after FROM tool_outputs o
            JOIN workflow_runs r ON r.id=o.run_id WHERE r.project_id=?1 AND o.run_id=?2 AND entry=?3",
            params![project as i64, run, entry],
            |row| Ok((
                row.get::<_, String>(0)?, index(row, 1)?, index(row, 2)?,
                row.get::<_, Option<i64>>(3)?.map(|n| n as u64),
                row.get::<_, bool>(4)?, row.get::<_, Option<i64>>(5)?, row.get::<_, Option<u32>>(6)?,
            )),
        ).optional().map_err(sql_error)? else {
            return Ok(Page::empty(State::Unavailable));
        };
        if let Some(days) = expired {
            return Ok(Page::empty(State::Expired { days }));
        }
        if let Some(at) = removed {
            return Ok(Page::empty(State::Removed { at }));
        }
        if !valid_key(&file) || cursor.is_some_and(|c| c.version != version) {
            return Err(Failure::Unavailable);
        }
        if cursor.is_none() {
            let indexed = self
                .conn
                .query_row(
                    "SELECT count(*) FROM tool_chunks WHERE run_id=?1 AND entry=?2",
                    params![run, entry],
                    |row| index(row, 0),
                )
                .map_err(sql_error)?;
            if indexed != count {
                return Err(Failure::Lost);
            }
        }
        let has_result: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM tool_chunks c
            WHERE c.run_id=?1 AND c.entry=?2 AND c.stream NOT IN ('\"target\"','\"folder\"') AND c.length>0
            AND NOT EXISTS(SELECT 1 FROM tool_chunks n WHERE n.run_id=?1 AND n.entry=?2 AND n.stream=c.stream AND n.generation>c.generation))",
            params![run, entry], |r| r.get(0),
        ).map_err(sql_error)?;
        let state = if expected != Some(count) || !complete {
            State::Incomplete
        } else if has_result {
            State::Complete
        } else {
            State::Empty
        };
        if count == 0 {
            return Ok(Page::empty(state));
        }
        let mut statement = self.conn.prepare(
            "SELECT seq,stream,generation,offset,length,digest,observed FROM tool_chunks c
             WHERE c.run_id=?1 AND c.entry=?2 AND (c.observed,c.seq)>(?3,?4) AND NOT EXISTS(
                SELECT 1 FROM tool_chunks n WHERE n.run_id=?1 AND n.entry=?2 AND n.stream=c.stream AND n.generation>c.generation)
             ORDER BY c.observed,c.seq LIMIT ?5").map_err(sql_error)?;
        let mut rows = statement
            .query(params![
                run,
                entry,
                cursor.map_or(0, |c| c.observed as i64),
                cursor.map_or(0, |c| c.after as i64),
                (PAGE_PARTS + 1) as i64
            ])
            .map_err(sql_error)?;
        let dir = self.result_dir(project)?;
        dir.lock_for_access().map_err(file_error)?;
        let mut handle = dir.result_file(&file, false, false).map_err(file_error)?;
        let mut page = Page::empty(state);
        let mut position = cursor.unwrap_or(Cursor {
            version,
            observed: 0,
            after: 0,
            returned: 0,
        });
        while let Some(row) = rows.next().map_err(sql_error)? {
            if page.parts.len() == PAGE_PARTS {
                page.next = Some(position);
                break;
            }
            position.observed = index(row, 6).map_err(sql_error)?;
            position.after = index(row, 0).map_err(sql_error)?;
            position.returned = position.returned.checked_add(1).ok_or(Failure::Lost)?;
            let stream: String = row.get(1).map_err(sql_error)?;
            let length = row.get::<_, u32>(4).map_err(sql_error)? as usize;
            let digest: String = row.get(5).map_err(sql_error)?;
            if length > CHUNK_BYTES {
                return Err(Failure::Lost);
            }
            let mut bytes = vec![0; length];
            handle
                .seek(SeekFrom::Start(index(row, 3).map_err(sql_error)?))
                .map_err(file_error)?;
            handle.read_exact(&mut bytes).map_err(file_error)?;
            if sha256(&bytes) != digest {
                return Err(Failure::Lost);
            }
            page.parts.push(Part {
                sequence: position.returned,
                generation: index(row, 2).map_err(sql_error)?,
                stream: serde_json::from_str::<Stream>(&stream).map_err(|_| Failure::Lost)?,
                text: String::from_utf8(bytes).map_err(|_| Failure::Lost)?,
            });
        }
        if page.parts.is_empty() {
            return Err(Failure::Lost);
        }
        Ok(page)
    }
}

fn index(row: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<u64> {
    let n: i64 = row.get(i)?;
    u64::try_from(n).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(i, n))
}

fn valid_key(key: &str) -> bool {
    key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests;
