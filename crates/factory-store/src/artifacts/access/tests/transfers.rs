use super::*;
use std::time::Instant;

const ROTATED: &str = "synthetic-new-credential";

fn policy() -> Scope {
    Scope {
        text: true,
        contents: true,
        automatic: true,
        ..Scope::default()
    }
}

impl Fixture {
    fn restart(self) -> Self {
        self.slot.shutdown();
        drop((self.sql, self.db));
        Self::open(self._home, ROTATED)
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "The test polls committed SQLite progress from an independent worker."
    )]
    fn wait(&self, version: &str, module: &str, progress: Progress) -> ArtifactTransfer {
        let start = Instant::now();
        loop {
            let mut rows = self.db.lock().unwrap().artifact_transfers(1).unwrap();
            let item = rows
                .drain(..)
                .find(|item| item.recipient.module == module && item.version == version)
                .unwrap();
            if item.progress == progress {
                return item;
            }
            assert!(
                start.elapsed() < WAIT,
                "expected {progress:?}, got {:?}",
                item.progress
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn block(&self) -> mpsc::Receiver<bool> {
        let (tx, rx) = mpsc::channel();
        *self.archive.block.lock().unwrap() = Some(tx);
        rx
    }
}

#[test]
fn offline_restart_uses_the_original_version_transfer_and_fresh_credential() {
    let f = Fixture::new();
    f.approve(FILE, policy());
    f.approve(
        INVENTORY,
        Scope {
            contents: false,
            ..policy()
        },
    );
    f.archive
        .replies
        .lock()
        .unwrap()
        .push_back(Outcome::Retryable {});
    let version = f.capture(1, "offline", "text/plain", BODY);
    let delivery = f.next(FILE, &version).payload;
    f.next(INVENTORY, &version);
    f.wait(&version, INVENTORY, Progress::Confirmed);
    let queued = f.wait(&version, FILE, Progress::Queued);
    assert!(queued.next_attempt_ms >= queued.last_attempt_ms.unwrap() + 1_000);
    assert_eq!(queued.attempts, 1);
    assert_eq!(queued.recipient.destination.as_deref(), Some("sample"));
    f.slot.shutdown();
    // A newer capture exists locally. Nothing should enqueue it during restart.
    f.capture(1, "latest", "text/plain", b"newer");
    let f = f.restart();
    let resumed = f.next(FILE, &version);
    assert_eq!(resumed.payload, delivery);
    assert_eq!(resumed.bytes.as_deref(), Some(BODY));
    let row = f.wait(&version, FILE, Progress::Confirmed);
    assert_eq!(row.attempts, 2);
    let rows = f.db.lock().unwrap().artifact_transfers(1).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(f.events.try_recv().is_err());
    let raw: String = f
        .sql
        .query_row(
            "SELECT group_concat(delivery||version_id||sha256||module_id||grant_revision||binding||
          destination||receipt_key||progress) FROM workflow_artifact_transfers",
            [],
            |r| r.get(0),
        )
        .unwrap();
    for private in ["private", ROTATED, TOKEN, "example.test", "command"] {
        assert!(!raw.contains(private));
    }
}

#[test]
fn a_receipt_survives_the_gap_before_confirmation_and_late_callbacks() {
    let f = Fixture::new();
    f.approve(FILE, policy());
    let version = f.capture(1, "confirmed", "text/plain", BODY);
    f.next(FILE, &version);
    let mut item = f.wait(&version, FILE, Progress::Confirmed);
    f.slot.shutdown();
    // Simulate interruption between the module host's receipt commit and
    // the worker's acknowledgement of this exact attempt.
    f.sql
        .execute(
            "UPDATE workflow_artifact_transfers SET progress='sending'",
            [],
        )
        .unwrap();
    let f = f.restart();
    let recovered = f.wait(&version, FILE, Progress::Confirmed);
    assert_eq!(recovered.id, item.id);
    item.progress = Progress::Sending;
    assert!(
        !f.db
            .lock()
            .unwrap()
            .finish_artifact_transfer(&item, Progress::Queued, 0)
            .unwrap()
    );
    assert_eq!(f.capture(1, "confirmed", "text/plain", BODY), version);
    assert_eq!(f.wait(&version, FILE, Progress::Confirmed).attempts, 1);
    assert!(f.events.try_recv().is_err());
}

#[test]
fn mixed_outcomes_are_per_version_and_unconfirmed_writes_wait_for_review() {
    let f = Fixture::new();
    f.approve(FILE, policy());
    f.archive.replies.lock().unwrap().extend([
        Outcome::Partial {},
        Outcome::Unknown {},
        Outcome::Rejected {},
    ]);
    let mut versions = vec![];
    for (attempt, progress) in [
        ("partial", Progress::Partial),
        ("uncertain", Progress::Unknown),
        ("refused", Progress::Rejected),
        ("confirmed", Progress::Confirmed),
    ] {
        let v = f.capture(1, attempt, "text/plain", BODY);
        f.next(FILE, &v);
        f.wait(&v, FILE, progress);
        versions.push((v, progress));
    }
    let f = f.restart();
    let next = f.capture(1, "new", "text/plain", BODY);
    f.next(FILE, &next);
    for (v, progress) in versions {
        assert_eq!(f.wait(&v, FILE, progress).attempts, 1);
    }
}

#[test]
fn pending_items_verify_bytes_and_destination_again_before_sending() {
    for change_endpoint in [false, true] {
        let f = Fixture::new();
        f.approve(FILE, policy());
        f.archive
            .replies
            .lock()
            .unwrap()
            .push_back(Outcome::Retryable {});
        let version = f.capture(1, "offline", "text/plain", BODY);
        f.next(FILE, &version);
        assert_eq!(f.wait(&version, FILE, Progress::Queued).attempts, 1);
        let expected = if change_endpoint {
            *f.endpoint.lock().unwrap() = "https://example.test/other".into();
            Progress::Cancelled
        } else {
            let file = BrukHome::at(f._home.path()).artifacts_dir().join(&version);
            std::fs::remove_file(&file).unwrap();
            std::fs::write(&file, vec![0; BODY.len()]).unwrap();
            Progress::Unavailable
        };
        f.wait(&version, FILE, expected);
        assert!(f.events.try_recv().is_err());
    }
}

#[test]
fn removal_revocation_reset_and_profile_switch_interrupt_readers_and_pending_work() {
    for stop in ["remove", "revoke", "reset", "switch"] {
        let f = Fixture::new();
        f.approve(FILE, policy());
        let stopped = f.block();
        let first = f.capture(1, "reading", "text/plain", BODY);
        f.next(FILE, &first);
        let next = f.capture(1, "queued", "text/plain", BODY);
        match stop {
            "remove" => {
                f.db.lock().unwrap().delete_project(1).unwrap();
            }
            "revoke" => {
                let review = f.host.review_artifacts(1, FILE).unwrap();
                f.host.set_artifact_access(&review, None).unwrap();
            }
            "switch" => {
                f.slot.begin_start();
            }
            _ => f.slot.stop_artifact_delivery(),
        }
        assert!(stopped.recv_timeout(WAIT).unwrap());
        if stop == "remove" {
            assert!(
                f.db.lock()
                    .unwrap()
                    .artifact_transfers(1)
                    .unwrap()
                    .is_empty()
            );
        }
        if stop == "revoke" {
            f.wait(&next, FILE, Progress::Cancelled);
            f.wait(&first, FILE, Progress::Unknown);
            // An interrupted reader may already have written the file.
            // Renewed consent cannot count as a negative acknowledgement.
            let grant = f.approve(FILE, policy());
            let job = Candidate {
                grant,
                run: RUN.into(),
                version: first,
            }
            .admit(f.db.clone(), &f.host, false)
            .unwrap();
            job.enqueue().unwrap();
            let new = f.capture(1, "new", "text/plain", BODY);
            f.next(FILE, &new);
        }
        assert!(f.events.try_recv().is_err());
    }
}

#[test]
fn cleanup_can_expire_a_waiting_file_without_substituting_or_losing_an_active_snapshot() {
    let f = Fixture::new();
    f.approve(FILE, policy());
    let stopped = f.block();
    let first = f.capture(1, "sending", "text/plain", BODY);
    f.next(FILE, &first);
    let other = f.capture(1, "waiting", "text/plain", b"second version");
    f.sql.execute(
        "INSERT INTO workflow_runs(id,project_id,project_name,workflow_id,workflow_name,run_number,
            status,provider,view_json,started_at,finished_at)
         VALUES (?1,1,'repo','workflow','workflow',1,?2,'local','{}',10,15)",
        params![RUN,serde_json::to_string(&factory_workflows::RunExecutionState::Succeeded).unwrap()]
    ).unwrap();
    assert_eq!(
        f.db.lock().unwrap().sweep_artifacts(100 * 86400).unwrap(),
        2
    );
    f.wait(&first, FILE, Progress::Sending);
    let expired = f.wait(&other, FILE, Progress::Unavailable);
    let status = &f.report(&[&other])[0];
    assert!(status.label.starts_with("Unavailable"));
    assert!(status.hint.contains("expired"));
    assert_eq!(status.action, None);
    assert!(status::retry(f.db.clone(), &f.host, &expired, false).is_err());
    f.slot.shutdown();
    assert!(stopped.recv_timeout(WAIT).unwrap());
    assert!(f.events.try_recv().is_err());
}

#[test]
fn retry_exhaustion_is_bounded_and_survives_a_restart() {
    let f = Fixture::new();
    f.approve(FILE, policy());
    f.archive
        .replies
        .lock()
        .unwrap()
        .extend([Outcome::Retryable {}, Outcome::Retryable {}]);
    let version = f.capture(1, "retry", "text/plain", BODY);
    f.next(FILE, &version);
    f.wait(&version, FILE, Progress::Queued);
    // Skip the middle backoff periods.
    f.sql
        .execute(
            "UPDATE workflow_artifact_transfers SET attempts=3, next_attempt_ms=0",
            [],
        )
        .unwrap();
    f.next(FILE, &version);
    assert_eq!(f.wait(&version, FILE, Progress::Retryable).attempts, 4);
    let f = f.restart();
    let other = f.capture(1, "fresh", "text/plain", BODY);
    f.next(FILE, &other);
    assert_eq!(f.wait(&version, FILE, Progress::Retryable).attempts, 4);
}

#[test]
fn newly_recognized_credentials_stop_a_retry_before_bytes_reach_the_exporter() {
    let f = Fixture::new();
    f.approve(FILE, policy());
    f.archive
        .replies
        .lock()
        .unwrap()
        .push_back(Outcome::Retryable {});
    let version = f.capture(1, "offline", "text/plain", ROTATED.as_bytes());
    f.next(FILE, &version);
    f.wait(&version, FILE, Progress::Queued);
    let f = f.restart();
    f.wait(&version, FILE, Progress::Rejected);
    assert!(f.events.try_recv().is_err());
}

impl Fixture {
    fn report(&self, versions: &[&str]) -> Vec<status::Status> {
        status::Selection::Step {
            project: 1,
            run: RUN.into(),
            versions: versions.iter().map(|v| (*v).to_owned()).collect(),
            database: Arc::downgrade(&self.db),
        }
        .read(&self.db, Some(&self.host))
        .unwrap()
    }
}

#[test]
fn mixed_archive_history_is_private_and_retry_is_scoped_to_one_recipient_and_attempt() {
    use status::Action;
    let f = Fixture::new();
    let local = f.capture(1, "before", "text/plain", BODY);
    f.approve(FILE, policy());
    f.approve(
        INVENTORY,
        Scope {
            contents: false,
            ..policy()
        },
    );
    let mut items = vec![];
    for (attempt, reply, outcome) in [
        ("one", Outcome::Partial {}, Progress::Partial),
        ("two", Outcome::Unknown {}, Progress::Unknown),
        ("three", Outcome::Rejected {}, Progress::Rejected),
    ] {
        f.archive.replies.lock().unwrap().push_back(reply);
        let version = f.capture(1, attempt, "text/plain", BODY);
        f.next(FILE, &version);
        f.next(INVENTORY, &version);
        f.wait(&version, INVENTORY, Progress::Confirmed);
        items.push(f.wait(&version, FILE, outcome));
    }
    let f = f.restart();
    let report = f.report(&[
        &local,
        &items[0].version,
        &items[1].version,
        &items[2].version,
    ]);
    assert_eq!(report.len(), 7);
    for row in &report {
        let diagnostic = format!("{} {}", row.label, row.hint);
        for private in [
            TOKEN,
            ROTATED,
            "private",
            "example.test",
            "object-123",
            "--label",
            "command",
        ] {
            assert!(!diagnostic.contains(private));
        }
        if row.label.contains(&local) {
            assert!(row.label.starts_with("Local only"));
            assert_eq!(row.action, None);
        } else {
            assert!(row.label.contains("Last attempt"));
            assert!(row.label.contains("sample"));
            if row.label.contains(INVENTORY) {
                assert!(row.label.starts_with("Confirmed"));
                assert!(row.label.contains("Inventory only"));
                assert_eq!(row.action, None);
            } else if row.label.starts_with("Rejected") {
                assert_eq!(row.action, Some(Action::Retry));
            } else {
                assert!(row.label.starts_with("Unknown") || row.label.starts_with("Partial"));
                assert_eq!(row.action, Some(Action::Review));
            }
        }
    }
    let page = Page {
        host: Arc::downgrade(&f.host),
        profile: "private".into(),
        project: "private".into(),
        review: f.host.review_artifacts(1, FILE).unwrap(),
    };
    let rows = status::Selection::destination(&page)
        .read(&f.db, Some(&f.host))
        .unwrap();
    assert_eq!(rows.len(), 4);
    assert!(
        rows.iter()
            .all(|r| r.label.contains(FILE) && !r.label.contains(INVENTORY))
    );

    let retry = |i: usize, accept| status::retry(f.db.clone(), &f.host, &items[i], accept);
    assert!(retry(0, false).is_err());
    assert!(retry(1, false).is_err());
    retry(2, false).unwrap();
    assert_eq!(
        f.next(FILE, &items[2].version).payload.delivery_id,
        items[2].id
    );
    let confirmed = f.wait(&items[2].version, FILE, Progress::Confirmed);
    assert!(retry(2, false).is_err());
    assert!(status::retry(f.db.clone(), &f.host, &confirmed, true).is_err());
    // A failed repeat cannot erase the possibility that the first attempt succeeded.
    f.archive
        .replies
        .lock()
        .unwrap()
        .push_back(Outcome::Rejected {});
    retry(1, true).unwrap();
    f.next(FILE, &items[1].version);
    let uncertain = f.wait(&items[1].version, FILE, Progress::Unknown);
    assert_eq!(uncertain.attempts, 2);
    assert!(retry(1, true).is_err());
    assert!(status::retry(f.db.clone(), &f.host, &uncertain, false).is_err());
    retry(0, true).unwrap();
    f.next(FILE, &items[0].version);
    f.wait(&items[0].version, FILE, Progress::Confirmed);
    for item in items {
        assert_eq!(
            f.wait(&item.version, INVENTORY, Progress::Confirmed)
                .attempts,
            1
        );
    }
    assert!(f.events.try_recv().is_err());
}

#[test]
fn pending_warnings_and_cancellation_follow_the_exact_attempt_and_project() {
    let f = Fixture::new();
    f.approve(FILE, policy());
    let stopped = f.block();
    let first = f.capture(1, "active", "text/plain", BODY);
    f.next(FILE, &first);
    let second = f.capture(1, "pending", "text/plain", BODY);
    let sending = f.wait(&first, FILE, Progress::Sending);
    let queued = f.wait(&second, FILE, Progress::Queued);
    assert!(status::warning(&f.db, Some(2)).is_none());
    for project in [None, Some(1)] {
        let warning = status::warning(&f.db, project).unwrap();
        assert!(warning.contains("2 pending archive deliveries"));
        assert!(warning.contains("cannot recall"));
    }
    let rows = f.report(&[&first, &second]);
    assert!(rows.iter().any(|r| r.label.starts_with("In progress")));
    assert!(rows.iter().any(|r| r.label.starts_with("Queued")));
    assert!(
        rows.iter()
            .all(|r| r.action == Some(status::Action::Cancel))
    );
    status::cancel(&f.db, &queued).unwrap();
    assert!(status::cancel(&f.db, &queued).is_err());
    assert!(status::warning(&f.db, None).unwrap().contains("1 pending"));
    status::cancel(&f.db, &sending).unwrap();
    assert!(stopped.recv_timeout(WAIT).unwrap());
    f.wait(&first, FILE, Progress::Unknown);
    f.wait(&second, FILE, Progress::Cancelled);
    assert!(status::warning(&f.db, Some(1)).is_none());
    assert!(f.report(&[&second])[0].label.starts_with("Cancelled"));
    assert!(f.events.try_recv().is_err());
}

#[test]
fn stale_retry_cannot_follow_a_changed_recipient_grant_or_file() {
    let f = Fixture::new();
    f.approve(FILE, policy());
    f.archive
        .replies
        .lock()
        .unwrap()
        .push_back(Outcome::Rejected {});
    let version = f.capture(1, "initial", "text/plain", BODY);
    f.next(FILE, &version);
    let item = f.wait(&version, FILE, Progress::Rejected);
    let retry = || status::retry(f.db.clone(), &f.host, &item, false);
    let file = BrukHome::at(f._home.path()).artifacts_dir().join(&version);
    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, vec![0; BODY.len()]).unwrap();
    assert!(retry().is_err());
    std::fs::write(&file, BODY).unwrap();
    let old = f.endpoint.lock().unwrap().clone();
    *f.endpoint.lock().unwrap() = "https://example.test/changed".into();
    assert_eq!(retry(), Err(CHANGED));
    *f.endpoint.lock().unwrap() = old;
    let review = f.host.review_artifacts(1, FILE).unwrap();
    f.host.set_artifact_access(&review, None).unwrap();
    assert_eq!(retry(), Err(CHANGED));
    assert_eq!(f.report(&[&version])[0].action, None);
    f.approve(FILE, policy());
    assert_eq!(retry(), Err(CHANGED));
    assert_eq!(f.report(&[&version])[0].action, None);
    assert!(f.events.try_recv().is_err());
}

#[test]
fn older_receipts_do_not_confirm_a_reconfigured_endpoint_with_the_same_public_id() {
    let f = Fixture::new();
    f.approve(FILE, policy());
    let version = f.capture(1, "report", "text/plain", BODY);
    f.next(FILE, &version);
    f.wait(&version, FILE, Progress::Confirmed);
    // Renewed access reuses the original receipt without another upload.
    Candidate {
        grant: f.approve(FILE, policy()),
        run: RUN.into(),
        version: version.clone(),
    }
    .admit(f.db.clone(), &f.host, false)
    .unwrap()
    .enqueue()
    .unwrap();
    let later = f.capture(1, "later", "text/plain", BODY);
    f.next(FILE, &later);
    f.wait(&later, FILE, Progress::Confirmed);
    *f.endpoint.lock().unwrap() = "https://example.test/changed".into();
    let page = Page {
        host: Arc::downgrade(&f.host),
        profile: "private".into(),
        project: "private".into(),
        review: f.host.review_artifacts(1, FILE).unwrap(),
    };
    let selection = status::Selection::destination(&page);
    let rows: Vec<_> = selection
        .read(&f.db, Some(&f.host))
        .unwrap()
        .into_iter()
        .filter(|row| row.label.contains(&version))
        .collect();
    assert_eq!(rows.len(), 3);
    assert!(rows[0].label.starts_with("Local only"));
    assert!(
        rows[1..]
            .iter()
            .all(|row| row.label.starts_with("Confirmed · Previous destination"))
    );
    assert!(
        rows.iter()
            .all(|row| row.action.is_none() && !row.label.contains("example.test"))
    );
    // A public ID may match a newly loaded credential in a saved profile.
    f.sql
        .execute(
            "UPDATE workflow_artifact_transfers SET destination=?1",
            [TOKEN],
        )
        .unwrap();
    assert!(!f.report(&[&version])[0].label.contains(TOKEN));
    assert!(
        !selection.read(&f.db, Some(&f.host)).unwrap()[1]
            .label
            .contains(TOKEN)
    );
    assert!(f.events.try_recv().is_err());
    let f = f.restart();
    assert!(selection.read(&f.db, Some(&f.host)).is_err());
}
