//! Manual cleanup uses the same ended-run policy and durable unlink queue
//! as expiry. The operator approves concrete runs and measured file sizes.
use super::{retention::UNAVAILABLE, *};

const CHANGED: StorageError = StorageError::ToolOutput(
    "The runs or their output changed. Review the refreshed list and try again.",
);
const BUSY: StorageError =
    StorageError::ToolOutput("Tool output is in use. Finish reading or saving it and try again.");

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OutputUsage {
    pub bytes: u64,
    pub affected: Vec<OutputRemoval>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputRemoval {
    pub project: String,
    pub number: u32,
    pub workflow: String,
    pub bytes: u64,
    id: String,
    end: Option<i64>,
    status: String,
    files: Vec<ResultFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResultFile {
    key: String,
    version: u64,
    bytes: u64,
}

impl OutputUsage {
    pub fn savings(&self) -> u64 {
        self.affected.iter().map(|r| r.bytes).sum()
    }
}

impl ProjectDatabase {
    pub fn tool_output_usage(&self) -> Result<OutputUsage, StorageError> {
        // Complete previously authorized removals, including a failed
        // unlink after a crash. Never count inaccessible bytes as freed.
        self.reconcile_output()?;
        self.in_transaction(|| self.measure_output(false))
    }

    fn measure_output(&self, exclusive: bool) -> Result<OutputUsage, StorageError> {
        let mut usage = OutputUsage::default();
        let Some(dir) = self.existing_output_dir()? else {
            return Ok(usage);
        };
        if exclusive {
            if !dir.try_lock_for_cleanup().map_err(|_| UNAVAILABLE)? {
                return Err(BUSY);
            }
        } else {
            dir.lock_for_access().map_err(|_| UNAVAILABLE)?;
        }
        let mut stmt=self.conn.prepare(
            "SELECT o.file_key,o.version,e.id,p.name,e.run_number,e.workflow_name,e.finished_at,e.status
             FROM tool_outputs o JOIN workflow_runs r ON r.id=o.run_id
             JOIN projects p ON p.id=r.project_id LEFT JOIN ended_runs e ON e.id=r.id
             WHERE o.removed_at IS NULL
             ORDER BY p.id,r.run_number,r.id,o.file_key")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            if !valid_key(&key) {
                return Err(UNAVAILABLE);
            }
            let file = match dir.result_file(&key, false, false) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err(UNAVAILABLE),
            };
            let bytes = file.metadata().map_err(|_| UNAVAILABLE)?.len();
            usage.bytes += bytes;
            let Some(id) = row.get::<_, Option<String>>(2)? else {
                continue;
            };
            if usage.affected.last().is_none_or(|last| last.id != id) {
                usage.affected.push(OutputRemoval {
                    id,
                    project: row.get(3)?,
                    number: row.get(4)?,
                    workflow: row.get(5)?,
                    end: row.get(6)?,
                    status: row.get(7)?,
                    bytes: 0,
                    files: vec![],
                });
            }
            let last = usage.affected.last_mut().unwrap();
            last.bytes += bytes;
            last.files.push(ResultFile {
                key,
                version: index(row, 1)?,
                bytes,
            });
        }
        Ok(usage)
    }

    pub fn clean_tool_output(&self, now: i64, shown: &OutputUsage) -> Result<u64, StorageError> {
        let retire = |expected: &[OutputRemoval]| {
            self.in_transaction(|| {
                // Concurrent writes to protected runs are harmless. A change to
                // any approved file or newly eligible run requires a new review.
                if self.measure_output(true)?.affected != expected {
                    return Err(CHANGED);
                }
                for run in expected {
                    self.retire_output(&run.id, now, None)?;
                }
                Ok(())
            })
        };
        match retire(&shown.affected) {
            Err(StorageError::Sqlite(e))
                if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) =>
            {
                let remaining = self.make_room_for_cleanup(now, shown)?;
                retire(&remaining)?;
            }
            outcome => outcome?,
        }
        self.reconcile_output()?;
        Ok(shown.savings())
    }
}

// SQLite needs a little free space for the first receipt, even when
// deleting a very large result. Fill actual blocks once per profile.
// Keep the random name in SQLite so an unrelated file is never claimed.
const RESERVE: &str = "tool_output_cleanup_reserve_v1";
const BLOCK: usize = 4096;
const BLOCKS: usize = 128;

impl ProjectDatabase {
    pub(super) fn reserve_cleanup_space(&self) -> Result<(), StorageError> {
        let Some(path) = self.path() else {
            return Ok(());
        };
        let dir = Directory::open(path.parent().ok_or(UNAVAILABLE)?).map_err(|_| UNAVAILABLE)?;
        let key = match self.get_app_setting_raw(RESERVE)? {
            Some(key) if valid_key(&key) => key,
            Some(_) => return Err(UNAVAILABLE),
            None => {
                let key = uuid::Uuid::new_v4().simple().to_string();
                self.set_app_setting_raw(RESERVE, &key)?;
                key
            }
        };
        let name = format!(".{key}.reserve");
        let mut file = dir
            .result_file(&name, true, true)
            .map_err(|_| UNAVAILABLE)?;
        if file.metadata().map_err(|_| UNAVAILABLE)?.len() == (BLOCKS * BLOCK) as u64 {
            return Ok(());
        }
        let block = [0_u8; BLOCK];
        for _ in 0..BLOCKS {
            file.write_all(&block).map_err(|_| UNAVAILABLE)?;
        }
        file.sync_all().map_err(|_| UNAVAILABLE)?;
        Ok(())
    }

    pub(super) fn release_cleanup_space(&self) -> Result<(), StorageError> {
        self.output.has_reserve.set(false);
        let Some(path) = self.path() else {
            return Ok(());
        };
        let Some(key) = self.get_app_setting_raw(RESERVE)? else {
            return Ok(());
        };
        if !valid_key(&key) {
            return Err(UNAVAILABLE);
        }
        let dir = Directory::open(path.parent().ok_or(UNAVAILABLE)?).map_err(|_| UNAVAILABLE)?;
        let name = format!(".{key}.reserve");
        match dir.result_file(&name, false, false) {
            Ok(file) => {
                drop(file);
                dir.remove(&name)
                    .and_then(|()| dir.sync())
                    .map_err(|_| UNAVAILABLE)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Err(UNAVAILABLE),
        }
        Ok(())
    }

    fn make_room_for_cleanup(
        &self,
        now: i64,
        shown: &OutputUsage,
    ) -> Result<Vec<OutputRemoval>, StorageError> {
        let mut remaining = shown.affected.clone();
        let (i, j) = remaining
            .iter()
            .enumerate()
            .flat_map(|(i, run)| {
                run.files
                    .iter()
                    .enumerate()
                    .map(move |(j, file)| (i, j, file.bytes))
            })
            .max_by_key(|t| t.2)
            .map(|(i, j, _)| (i, j))
            .ok_or(UNAVAILABLE)?;
        let first = remaining[i].files.remove(j);
        remaining[i].bytes -= first.bytes;
        if remaining[i].files.is_empty() {
            remaining.remove(i);
        }
        self.in_transaction(|| {
            if self.measure_output(true)?.affected != shown.affected {
                return Err(CHANGED);
            }
            self.release_cleanup_space()?;
            self.conn.execute(
                "UPDATE tool_outputs SET removed_at=?2, version=version+1, bytes=0, chunks=0
                 WHERE file_key=?1 AND removed_at IS NULL",
                params![first.key, now],
            )?;
            Ok(())
        })?;
        self.reconcile_output()?;
        Ok(remaining)
    }
}
