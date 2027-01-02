//! Private reading state lives outside the run, journal and audit trail.
use super::{ProjectDatabase, ProjectId, StorageError};
use factory_workflows::run_description::change::Bookmark;
use rusqlite::params;

impl ProjectDatabase {
    pub(super) fn keep_bookmarks(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS review_bookmarks (
                run_id TEXT NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
                context TEXT NOT NULL,
                section TEXT NOT NULL,
                mark TEXT NOT NULL,
                PRIMARY KEY (run_id, context, section)
            );",
        )?;
        Ok(())
    }

    pub fn review_bookmarks(
        &self,
        project: ProjectId,
        run: &str,
    ) -> Result<Vec<Bookmark>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT mark FROM review_bookmarks b JOIN workflow_runs r ON b.run_id=r.id
             WHERE b.run_id=?1 AND r.project_id=?2",
        )?;
        stmt.query_map(params![run, project as i64], |r| r.get::<_, String>(0))?
            .map(|s| Ok(serde_json::from_str(&s?)?))
            .collect()
    }

    pub fn set_review_bookmark(
        &self,
        project: ProjectId,
        run: &str,
        mark: &Bookmark,
        seen: bool,
    ) -> Result<bool, StorageError> {
        let encoded = serde_json::to_string(mark)?;
        let sql = if seen {
            "INSERT INTO review_bookmarks(run_id,context,section,mark)
             SELECT id,?3,?4,?5 FROM workflow_runs WHERE id=?1 AND project_id=?2
             ON CONFLICT(run_id,context,section) DO UPDATE SET mark=excluded.mark"
        } else {
            "DELETE FROM review_bookmarks
             WHERE run_id=?1 AND context=?3 AND section=?4 AND mark=?5
             AND EXISTS (SELECT 1 FROM workflow_runs WHERE id=?1 AND project_id=?2)"
        };
        Ok(self.conn.execute(
            sql,
            params![run, project as i64, mark.context, mark.section, encoded],
        )? == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::run_record;
    use super::*;
    use factory_workflows::run_description::change::Part;

    #[test]
    fn scoped_to_the_project_and_run_and_removed_with_them() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        let project = db.register_project("web", "/app", "main", "").unwrap();
        let other = db.register_project("more", "/other", "main", "").unwrap();
        let mark = Part {
            path: Some("a/b".parse().unwrap()),
            title: "Example".into(),
            description: None,
            commands: vec![],
            files: vec![],
        }
        .bookmark(Some("gate"), None);
        for run in ["a", "b"] {
            db.save_workflow_run(&run_record(run, &project)).unwrap();
            assert!(!db.set_review_bookmark(other.id, run, &mark, true).unwrap());
            assert!(
                db.set_review_bookmark(project.id, run, &mark, true)
                    .unwrap()
            );
            assert!(db.review_bookmarks(other.id, run).unwrap().is_empty());
            assert_eq!(
                db.review_bookmarks(project.id, run).unwrap(),
                std::slice::from_ref(&mark)
            );
        }
        let count = || {
            db.conn
                .query_row("SELECT COUNT(*) FROM review_bookmarks", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };
        db.delete_reviewed_run(&db.run_removal_impact("a").unwrap())
            .unwrap();
        assert_eq!(count(), 1);
        assert!(
            !db.set_review_bookmark(project.id, "a", &mark, true)
                .unwrap()
        );
        assert!(
            db.set_review_bookmark(project.id, "b", &mark, false)
                .unwrap()
        );
        assert_eq!(count(), 0);
        assert!(
            db.set_review_bookmark(project.id, "b", &mark, true)
                .unwrap()
        );
        db.delete_project(project.id).unwrap();
        assert_eq!(count(), 0);
    }
}
