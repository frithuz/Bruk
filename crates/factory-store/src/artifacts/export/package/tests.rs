use super::super::{Catalog, Choice, File};
use super::*;
use factory_config::BrukHome;
use factory_secrets::HandledSecrets;
use factory_storage::ProjectDatabase;
use factory_verify::verify;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
};
use tempfile::{TempDir, tempdir};
use uuid::Uuid;

fn fixture() -> (TempDir, Catalog, Connection) {
    let home = tempdir().unwrap();
    let path = home.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    db.register_project("private", home.path().join("repo"), "main", "")
        .unwrap();
    let sql = Connection::open(&path).unwrap();
    let dir = BrukHome::with_database_path(&path).artifacts_dir();
    fs::create_dir(&dir).unwrap();
    let db = Arc::new(Mutex::new(db));
    let mut choices = vec![];
    for (i, bytes) in [
        b"{\"v\":1}".as_slice(),
        b"\xffprivate-token\x00",
        b"failed",
        b"retry",
        b"unselected",
    ]
    .iter()
    .enumerate()
    {
        let version = Uuid::new_v4().to_string();
        sql.execute(
            "INSERT INTO workflow_artifacts
                (version_id,project_id,run_id,invocation,attempt,name,media_type,
                 byte_count,created_at_ms,sha256,ready,schema_version)
             VALUES(?1,1,'private-run','private/step',?2,'private-output',?3,?4,1,?5,1,?6)",
            params![
                version,
                format!("private-attempt-{i}"),
                if i == 0 {
                    "application/json"
                } else {
                    "application/octet-stream"
                },
                bytes.len() as i64,
                sha256(bytes),
                (i == 0).then_some(7)
            ],
        )
        .unwrap();
        fs::write(dir.join(&version), bytes).unwrap();
        let record = db
            .lock()
            .unwrap()
            .artifact_version(1, "private-run", &version)
            .unwrap()
            .unwrap();
        choices.push(Choice {
            title: "private".into(),
            file: File {
                db: db.clone(),
                record,
                previous: None,
            },
        });
    }
    let review = json!({
        "invocation":"private-review", "attempt":"a2bcff44-ed4a-4145-97d2-902ea98de24d",
        "started_ms":0, "scope":{"lanes":[],"inputs":{"plan":choices[0].file.version()}},
        "outcome":"Completed","failed_step":false,"outputs":{},
        "review":{"gate_id":"private-gate","required":{"plan":true},"choice":"private-choice"}
    });
    sql.execute(
        "INSERT INTO workflow_artifact_attempts(project_id, run_id, invocation, attempt, issued, details)
         VALUES(1, 'private-run', 'private-review', 'a2bcff44-ed4a-4145-97d2-902ea98de24d', 0, ?1)",
        [review.to_string()],
    ).unwrap();
    let catalog = Catalog {
        project: "private".into(),
        choices,
        project_ref: sha256("project"),
        db,
    };
    (home, catalog, sql)
}

fn check_contents(folder: &Path, versions: &[&str]) {
    let files = fs::read_dir(folder)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            assert!(entry.file_type().unwrap().is_file());
            assert_eq!(entry.metadata().unwrap().permissions().mode() & 0o111, 0);
            entry.file_name().into_string().unwrap()
        })
        .collect::<BTreeSet<_>>();
    let mut expected = BTreeSet::from(["manifest.jsonl".to_owned(), "COMPLETE".to_owned()]);
    expected.extend(versions.iter().map(|version| format!("{version}.bin")));
    assert_eq!(files, expected);
    assert_eq!(verify(folder, None).unwrap().files, versions.len());
}

#[test]
fn fresh_and_legacy_packages_match_the_saved_original() {
    let (_home, catalog, _sql) = fixture();
    let version = catalog.choices[0].file.version();
    let expected = format!("original:{version}:sha256:{}", sha256(br#"{"v":1}"#));
    let out = tempdir().unwrap();
    catalog
        .prepare([0].into(), true, HandledSecrets::new())
        .unwrap()
        .save(out.path(), &AtomicBool::new(false))
        .unwrap();
    let folder = fs::read_dir(out.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    check_contents(&folder, &[version]);
    let current = verify(&folder, Some(&expected)).unwrap();
    assert_eq!(current.matched.as_deref(), Some(version));

    // Version 1 packages from earlier releases can also contain an untrusted script.
    fs::write(folder.join("verify.py"), [0xff, 0, 0xfe]).unwrap();
    assert_eq!(verify(&folder, Some(&expected)).unwrap(), current);
}

#[test]
fn scope_and_disposition_survive_cleanup_between_preview_and_save() {
    let (home, catalog, sql) = fixture();
    let secrets = HandledSecrets::new();
    secrets.add("token", &secrecy::SecretString::from("private-token"));
    let plan = catalog.prepare((0..4).collect(), true, secrets).unwrap();
    assert!(plan.items[1].summary().contains("sensitive"));
    let expired = catalog.choices[2].file.version();
    sql.execute(
        "UPDATE workflow_artifacts SET expired_at=2 WHERE version_id=?1",
        [expired],
    )
    .unwrap();
    let missing = catalog.choices[3].file.version();
    fs::remove_file(BrukHome::at(home.path()).artifacts_dir().join(missing)).unwrap();
    let out = tempdir().unwrap();
    plan.save(out.path(), &AtomicBool::new(false)).unwrap();
    let package = fs::read_dir(out.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let manifest = fs::read_to_string(package.join("manifest.jsonl")).unwrap();
    for private in [
        "private",
        "unselected",
        "note",
        "cost",
        "timeline",
        "metadata",
        "transcript",
        "machine",
        catalog.choices[4].file.version(),
    ] {
        assert!(!manifest.contains(private));
    }
    let rows = manifest
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["schema_version"], 7);
    assert_eq!(rows[0]["media_type"], "application/json");
    assert_eq!(
        rows[0]["review_refs"],
        json!(["a2bcff44-ed4a-4145-97d2-902ea98de24d"])
    );
    assert_eq!(rows[0]["representation"], "original");
    for (row, state) in rows
        .iter()
        .zip(["exported", "omitted", "expired", "unavailable"])
    {
        assert_eq!(row["availability"], state);
        if state != "exported" {
            assert!(row["file"].is_null());
            assert_eq!(row["review_refs"], json!([]));
        }
    }
    check_contents(&package, &[catalog.choices[0].file.version()]);
}

#[test]
fn cancellation_full_disk_and_corrupt_copy_leave_no_finished_export() {
    let (_home, catalog, _sql) = fixture();
    let plan = catalog
        .prepare([0].into(), true, HandledSecrets::new())
        .unwrap();
    let out = tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    for failure in ["full", "corrupt", "manifest.jsonl", "COMPLETE", "cancel"] {
        let result = plan.write_package(out.path(), &cancel, |dir, name, bytes| {
            if failure == name {
                return write(dir, name, b"corrupt");
            }
            if name.ends_with(".bin") {
                assert!(dir.local_size("INCOMPLETE")?.is_some());
                assert!(dir.local_size("COMPLETE")?.is_none());
                match failure {
                    "full" => return Err(io::ErrorKind::StorageFull.into()),
                    "corrupt" => return write(dir, name, b"{\"v\":2}"),
                    "cancel" => cancel.store(true, Ordering::Release),
                    _ => (),
                }
            }
            write(dir, name, bytes)
        });
        let error = result.unwrap_err();
        assert!(match failure {
            "full" => error.contains("Insufficient disk space"),
            "corrupt" | "manifest.jsonl" | "COMPLETE" => error.contains("verify"),
            _ => error == CANCELED,
        });
        assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
    }
}

#[test]
fn inventory_never_includes_bytes_even_if_a_source_reappears() {
    let (home, catalog, _sql) = fixture();
    let path = BrukHome::at(home.path())
        .artifacts_dir()
        .join(catalog.choices[0].file.version());
    let original = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let plan = catalog
        .prepare([0, 1].into(), false, HandledSecrets::new())
        .unwrap();
    fs::write(path, original).unwrap();
    let out = tempdir().unwrap();
    plan.save(out.path(), &AtomicBool::new(false)).unwrap();
    let package = fs::read_dir(out.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let manifest = fs::read_to_string(package.join("manifest.jsonl")).unwrap();
    assert!(manifest.contains("unavailable") && manifest.contains("omitted"));
    check_contents(&package, &[]);
}

#[cfg(unix)]
#[test]
fn folder_replacement_neither_redirects_writes_nor_deletes_unrelated_files() {
    let (_home, catalog, _sql) = fixture();
    let plan = catalog
        .prepare([0].into(), true, HandledSecrets::new())
        .unwrap();
    let out = tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    let alias = out.path().join("alias");
    std::os::unix::fs::symlink(out.path(), &alias).unwrap();
    assert!(plan.save(&alias, &cancel).is_err());
    fs::remove_file(alias).unwrap();

    let moved = out.path().join("moved");
    let result = plan.write_package(out.path(), &cancel, |dir, name, bytes| {
        if name.ends_with(".bin") {
            let path = fs::read_dir(out.path())?.next().unwrap()?.path();
            fs::rename(&path, &moved)?;
            fs::create_dir(&path)?;
            fs::write(path.join("keep"), "unrelated")?;
            fs::write(moved.join("keep"), "unrelated")?;
        }
        write(dir, name, bytes)
    });
    assert!(result.is_err());
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), 2);
    for entry in fs::read_dir(out.path()).unwrap() {
        let path = entry.unwrap().path();
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
        assert_eq!(fs::read(path.join("keep")).unwrap(), b"unrelated");
    }
}

#[test]
fn capture_flags_and_credentials_learned_after_preview_both_prevent_export() {
    let (_home, mut catalog, _sql) = fixture();
    catalog.choices[0].file.record.sensitive = true;
    let secrets = HandledSecrets::new();
    let plan = catalog
        .prepare([0, 1].into(), true, secrets.clone())
        .unwrap();
    assert!(plan.items[0].summary().contains("sensitive"));
    assert!(plan.items[1].summary().contains("Include original"));
    secrets.add("token", &secrecy::SecretString::from("private-token"));
    let out = tempdir().unwrap();
    plan.save(out.path(), &AtomicBool::new(false)).unwrap();
    let path = fs::read_dir(out.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    check_contents(&path, &[]);
    for line in fs::read_to_string(path.join("manifest.jsonl"))
        .unwrap()
        .lines()
    {
        let record = serde_json::from_str::<Value>(line).unwrap();
        assert_eq!(record["availability"], "omitted");
        assert!(record["media_type"].is_null() && record["file"].is_null());
    }
}

#[test]
fn a_module_can_stream_only_the_selected_verified_version_in_its_profile() {
    use factory_module_api::{
        CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
        artifact::{Contribution, Delivery, Destination, Exporter, Outcome, Reader},
    };
    use factory_modules::{ModuleHost, ModuleHostConfig, artifacts::Access};

    struct Archive;
    impl Module for Archive {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("test.archive"), "Archive", "1")
                .with_capability(Capability::ArtifactExport)
                .with_artifact_exporter(Contribution {
                    version: 1,
                    contents: true,
                })
        }

        fn artifact_exporter(&self) -> Option<Arc<dyn Exporter>> {
            Some(Arc::new(Self))
        }
    }
    impl Exporter for Archive {
        fn destination(&self, _: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
            Ok(Some(Destination {
                id: "test".into(),
                label: "Test".into(),
                endpoint: None,
            }))
        }

        fn export(
            &self,
            _: &ModuleContext,
            item: &Delivery,
            reader: Option<Arc<dyn Reader>>,
            _: &CancelToken,
        ) -> Outcome {
            assert_eq!(
                item.manifest.media_type.as_deref(),
                Some("application/json")
            );
            assert_eq!(item.manifest.schema_version, Some(7));
            assert!(!serde_json::to_string(item).unwrap().contains("private"));
            let reader = reader.unwrap();
            assert_eq!(reader.next_chunk().unwrap(), br#"{"v":1}"#);
            assert!(reader.next_chunk().unwrap().is_empty());
            Outcome::Confirmed { receipt: None }
        }
    }
    let (home, catalog, sql) = fixture();
    let config = |path| ModuleHostConfig::for_home(&BrukHome::at(path)).unwrap();
    let secrets = HandledSecrets::new();
    let host = ModuleHost::start(
        config(home.path()).with_handled_secrets(secrets.clone()),
        vec![Arc::new(Archive)],
    );
    assert!(host.artifact_offer("test.archive").unwrap().is_none());
    host.set_module_enabled("test.archive", true).unwrap();
    let offer = host.artifact_offer("test.archive").unwrap().unwrap();
    let access = Access {
        inventory: true,
        contents: true,
        format: true,
        executions: false,
    };
    let file = &catalog.choices[0].file;
    let cancel = CancelToken::new();
    let approve = |file: &File| file.approve_delivery(&host, &offer, access, Uuid::new_v4());
    let approval = approve(file).unwrap();
    assert_eq!(
        file.deliver(&host, &approval, &cancel),
        Outcome::Confirmed { receipt: None }
    );
    let other = &catalog.choices[1].file;
    assert_eq!(
        other.deliver(&host, &approval, &cancel),
        Outcome::Rejected {}
    );
    let private = approve(other).unwrap();
    secrets.add("token", &secrecy::SecretString::from("private-token"));
    assert_eq!(
        other.deliver(&host, &private, &cancel),
        Outcome::Rejected {}
    );
    let elsewhere = tempdir().unwrap();
    let foreign = ModuleHost::start(config(elsewhere.path()), vec![Arc::new(Archive)]);
    foreign.set_module_enabled("test.archive", true).unwrap();
    assert!(
        file.approve_delivery(&foreign, &offer, access, Uuid::new_v4())
            .is_err()
    );
    assert_eq!(
        file.deliver(&foreign, &approval, &cancel),
        Outcome::Cancelled {}
    );
    let inventory = file
        .approve_delivery(
            &host,
            &offer,
            Access {
                contents: false,
                ..access
            },
            Uuid::new_v4(),
        )
        .unwrap();
    assert!(inventory.delivery().manifest.media_type.is_some());
    sql.execute(
        "UPDATE workflow_artifacts SET sensitive=1 WHERE version_id=?1",
        [file.version()],
    )
    .unwrap();
    assert!(approve(file).is_err());
    assert_eq!(
        file.deliver(&host, &inventory, &cancel),
        Outcome::Rejected {}
    );
    assert_eq!(
        file.deliver(&host, &approval, &cancel),
        Outcome::Rejected {}
    );
    sql.execute(
        "UPDATE workflow_artifacts SET sensitive=0 WHERE version_id=?1",
        [file.version()],
    )
    .unwrap();
    fs::write(
        BrukHome::at(home.path())
            .artifacts_dir()
            .join(file.version()),
        br#"{"v":2}"#,
    )
    .unwrap();
    assert_eq!(
        file.deliver(&host, &approval, &cancel),
        Outcome::Rejected {}
    );
}
