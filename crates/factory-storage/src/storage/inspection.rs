//! A fresh, read-only transaction for a narrowly projected saved-data query.
//! This path never enters ProjectDatabase setup, recovery or preferences migration.
use rusqlite::{Connection, OpenFlags};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone)]
pub struct Saved(Option<PathBuf>);

#[derive(Debug, Clone, Copy)]
pub struct Unavailable;

impl From<rusqlite::Error> for Unavailable {
    fn from(_: rusqlite::Error) -> Self {
        Self
    }
}

fn regular(file: &Path) -> Result<bool, Unavailable> {
    match file.symlink_metadata() {
        Ok(m) if m.is_file() => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(Unavailable),
    }
}

impl Saved {
    pub fn system() -> Self {
        Self(factory_config::bruk_home::resolve_system_home().map(|h| h.database_path().to_owned()))
    }

    fn read<T>(
        &self,
        query: impl FnOnce(&Connection) -> Result<T, Unavailable>,
    ) -> Result<T, Unavailable> {
        let db = self.0.as_deref().ok_or(Unavailable)?;
        if !regular(db)? || regular(&db.with_extension("db-journal"))? {
            return Err(Unavailable);
        }
        let wal = db.with_extension("db-wal");
        let shm = db.with_extension("db-shm");
        let active = regular(&wal)?;
        if active != regular(&shm)? {
            return Err(Unavailable);
        }
        let before = fs::metadata(db)
            .and_then(|m| m.modified())
            .map_err(|_| Unavailable)?;
        // An ordinary read-only open can still create WAL files. Use immutable
        // only for a closed database. For live readers require both sidecars and
        // request a read-only shared-memory mapping, preserving committed WAL data.
        let path = db.canonicalize().map_err(|_| Unavailable)?;
        let mut uri = "file:".to_owned();
        for b in path.to_str().ok_or(Unavailable)?.bytes() {
            if b.is_ascii_alphanumeric() || b"/-._".contains(&b) {
                uri.push(char::from(b))
            } else {
                use std::fmt::Write;
                write!(uri, "%{b:02X}").unwrap();
            }
        }
        uri.push_str(if active {
            "?mode=ro&readonly_shm=1"
        } else {
            "?mode=ro&immutable=1"
        });
        let conn = Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::ZERO)?;
        conn.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY; BEGIN",
        )?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != super::SCHEMA_MIGRATIONS.len() as i64 {
            return Err(Unavailable);
        }
        let result = query(&conn)?;
        if !active
            && (regular(&wal)?
                || regular(&shm)?
                || regular(&db.with_extension("db-journal"))?
                || fs::metadata(db).and_then(|m| m.modified()).ok() != Some(before))
        {
            return Err(Unavailable);
        }
        Ok(result)
    }

    /// Can a consistent transaction be opened on a supported schema?
    pub fn available(&self) -> bool {
        self.read(|_| Ok(())).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn contents(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let p = e.unwrap().path();
                let bytes = fs::read(&p).unwrap();
                (p, bytes)
            })
            .collect()
    }
    #[test]
    fn read_from_separate_process() {
        let Some(db) = std::env::var_os("BRUK_INSPECTION_TEST_DB") else {
            return;
        };
        let saved = Saved(Some(db.into()));
        let count: i64 = saved
            .read(|conn| Ok(conn.query_row("SELECT count(*) FROM projects", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn absent_closed_and_live_wal() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("private ?#");
        let db = dir.join("bruk.db");
        let saved = Saved(Some(db.clone()));
        assert!(!saved.available());
        assert!(!dir.exists());
        let writer = super::super::ProjectDatabase::open(&db).unwrap();
        let count = || {
            saved
                .read(|conn| {
                    Ok(conn
                        .query_row("SELECT count(*) FROM projects", [], |r| r.get::<_, i64>(0))?)
                })
                .unwrap()
        };
        writer
            .conn
            .execute(
                "INSERT INTO projects(name,root_path) VALUES('a','PRIVATE')",
                [],
            )
            .unwrap();
        let before = contents(&dir);
        // SQLite reuses the writer's writable shm mapping in the same process.
        // The help executable always opens its own read-only mapping.
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage::inspection::tests::read_from_separate_process",
            ])
            .env("BRUK_INSPECTION_TEST_DB", &db)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(contents(&dir) == before);
        drop(writer);
        let before = contents(&dir);
        assert_eq!(count(), 1);
        assert_eq!(contents(&dir), before);
        let writer = Connection::open(&db).unwrap();
        writer.pragma_update(None, "user_version", 999).unwrap();
        drop(writer);
        let before = contents(&dir);
        assert!(!saved.available());
        assert_eq!(contents(&dir), before);
    }
}

pub struct Project {
    pub id: i64,
    pub name: String,
}

fn project(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    let name: String = row.get(1)?;
    let name =
        if name.len() > 256 || name.contains(['/', '\\']) || name.chars().any(char::is_control) {
            "[name withheld]".to_owned()
        } else {
            name
        };
    Ok(Project {
        id: row.get(0)?,
        name,
    })
}

impl Saved {
    pub fn projects(&self, after: i64) -> Result<Vec<Project>, Unavailable> {
        self.read(|conn|{
 let mut statement=conn.prepare("SELECT id, substr(name,1,257) FROM projects WHERE id>?1 AND id>0 ORDER BY id LIMIT 51")?;
 Ok(statement.query_map([after],project)?.collect::<Result<_,_>>()?)
 })
    }

    pub fn project(&self, id: i64) -> Result<Project, Unavailable> {
        self.read(|conn| {
            Ok(conn.query_row(
                "SELECT id, substr(name,1,257) FROM projects WHERE id=?1 AND id>0",
                [id],
                project,
            )?)
        })
    }
}
