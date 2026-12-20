//! Derive expected deliveries from the two independently verified originals.
//! Compare the journal, SDK, HTTP handler and downloaded bucket separately.
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use factory_module_api::artifact::valid_uuid;
use factory_test_support::{Archive, Direction, Frame, Request};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const SDK: &str = "acme.archive";
const LANGFUSE: &str = "bruk.langfuse";

struct Version {
    manifest: Value,
    bytes: Vec<u8>,
}

fn offline(profile: &Path) -> Result<[Version; 2]> {
    let mut packages = vec![];
    for item in fs::read_dir(profile)? {
        let item = item?;
        if item
            .file_name()
            .as_encoded_bytes()
            .starts_with(b"bruk-artifacts-")
        {
            packages.push(item.path());
        }
    }
    ensure!(packages.len() == 1, "expected one offline package");
    let folder = &packages[0];
    let report = factory_verify::verify(folder, None).context("invalid offline package")?;
    ensure!(
        report.files == 2 && report.omissions.is_empty(),
        "missing or extra offline files"
    );
    let contents = fs::read_to_string(folder.join("manifest.jsonl"))?;
    let rows: Vec<Value> = contents
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let text = json!(rows).to_string();
    for marker in ["metadata", "cpu_model", "credentials", "PRIVATE-"] {
        ensure!(
            !contents.contains(marker) && !text.contains(marker),
            "unexpected metadata in offline manifest"
        );
    }
    ensure!(
        rows.len() == 2
            && rows[0]["review_refs"]
                .as_array()
                .is_some_and(|r| r.len() == 1)
            && rows[0]["run_ref"].is_string()
            && rows[0]["run_ref"] == rows[1]["run_ref"]
            && rows[0]["version_id"] != rows[1]["version_id"],
        "wrong offline selection"
    );
    let expected: Value = serde_json::from_str(include_str!(
        "../../../../../examples/artifacts/expected.json"
    ))?;
    let version = |row: &Value, label: &str| -> Result<Version> {
        ensure!(
            row["representation"] == "original" && row["sha256"] == expected["sha256"][label],
            "wrong {label} digest"
        );
        let bytes = fs::read(folder.join(row["file"].as_str().context("missing filename")?))?;
        ensure!(
            row["byte_count"] == bytes.len()
                && row["sha256"] == hex::encode(Sha256::digest(&bytes)),
            "{label} changed after offline verification"
        );
        let manifest = json!({"version_id":row["version_id"], "byte_count":row["byte_count"], "sha256":row["sha256"]});
        Ok(Version { manifest, bytes })
    };
    Ok([version(&rows[0], "plan2")?, version(&rows[1], "passed")?])
}

#[derive(Default)]
struct Expected {
    remaining: Vec<Value>,
    ids: HashSet<String>,
    exports: Vec<(usize, Value, bool)>,
    restored: HashMap<String, Value>,
    calls: Vec<(String, Vec<u8>)>,
    commits: HashMap<String, Value>,
}

impl Expected {
    fn delivery(
        &mut self,
        file: &Version,
        module: &str,
        contents: bool,
        progress: &str,
        attempts: u64,
    ) -> Result<String> {
        let version = &file.manifest["version_id"];
        let index = self
            .remaining
            .iter()
            .position(|row| row["module"] == module && &row["version"] == version)
            .context("missing requested delivery")?;
        let row = self.remaining.swap_remove(index);
        let id = row["delivery"].as_str().context("missing delivery ID")?;
        ensure!(
            valid_uuid(id) && self.ids.insert(id.to_owned()),
            "invalid or repeated delivery ID"
        );
        ensure!(
            row == json!({"version":version, "delivery":id,"sha256":file.manifest["sha256"],
            "module":module, "contents":contents,"progress":progress,"attempts":attempts}),
            "wrong {module} status, attempts or grant"
        );
        Ok(id.to_owned())
    }

    fn sdk(
        &mut self,
        file: &Version,
        port: u16,
        status: &str,
        inventory: bool,
        retry: bool,
    ) -> Result<()> {
        let contents = !inventory;
        let attempts = if status == "Cancelled" {
            0
        } else if retry {
            3
        } else {
            1
        };
        let id = self.delivery(file, SDK, contents, status, attempts)?;
        let url = format!("/archive/{id}");
        let record = json!({"version":1,"artifact":file.manifest,"contents":contents});
        let delivery = json!({"version":1,"delivery_id":id,"manifest":file.manifest,
            "destination":{"id":format!("loopback.{port}"), "label":format!("Test archive on port {port}"),
                "endpoint":format!("http://127.0.0.1:{port}/archive")}});
        for attempt in 0..attempts {
            // The final explicit retry is requested only after reopening the profile.
            self.exports
                .push((if attempt == 2 { 2 } else { 1 }, delivery.clone(), contents));
            if contents {
                self.calls.push((format!("{url}/0"), file.bytes.clone()));
            }
            if status == "Confirmed" && (!retry || attempt != 0) {
                self.calls.push((url.clone(), serde_json::to_vec(&record)?));
            }
        }
        if status == "Confirmed" {
            if contents {
                let version = file.manifest["version_id"]
                    .as_str()
                    .context("missing version")?;
                let sha = file.manifest["sha256"].as_str().context("missing digest")?;
                self.restored.insert(
                    id.clone(),
                    json!({"delivery":delivery,"receipt":format!("v1.{id}.{version}.{sha}")}),
                );
            }
            self.commits.insert(id, record);
        }
        Ok(())
    }

    fn verify_http(&self, calls: &[Arc<Request>], storage: &Archive) -> Result<()> {
        let mut expected = self.commits.clone();
        for (id, record) in storage.committed() {
            ensure!(
                expected.remove(id).as_ref() == Some(record),
                "extra or changed HTTP commit"
            );
        }
        ensure!(expected.is_empty(), "missing HTTP commit");
        ensure!(
            calls.len() == self.calls.len(),
            "missing or extra HTTP request"
        );
        for ((path, bytes), request) in self.calls.iter().zip(calls) {
            let verb = if path.ends_with("/0") { "PUT" } else { "POST" };
            ensure!(
                &request.path == path && request.method == verb,
                "incorrect HTTP method, order or delivery"
            );
            if verb == "PUT" {
                ensure!(
                    &request.body == bytes,
                    "unexpected file bytes at HTTP archive"
                );
            } else {
                ensure!(
                    serde_json::from_slice::<Value>(&request.body)?
                        == serde_json::from_slice::<Value>(bytes)?,
                    "unexpected HTTP manifest"
                );
            }
        }
        Ok(())
    }

    fn verify_sdk(&self, frames: &[Arc<Frame>]) -> Result<()> {
        let mut registrations = [0; 3];
        let mut registered = [0; 3];
        let mut shutdowns = [0; 3];
        let mut restored = self.restored.clone();
        let mut exports = self.exports.iter();
        let mut chunks = self.calls.iter().filter(|(path, _)| path.ends_with("/0"));
        for frame in frames {
            let msg = frame.json()?;
            let method = msg["method"].as_str().unwrap_or_default();
            ensure!(
                !method.starts_with("telemetry."),
                "telemetry sent to file handler"
            );
            let slot = frame.connection;
            ensure!(slot < 3, "unexpected SDK restart");
            if frame.direction == Direction::FromSdk {
                ensure!(
                    method != "callback.artifact_read"
                        || self.exports.iter().any(|(_, _, read)| *read),
                    "unapproved SDK file read"
                );
                if let Some(contribution) = msg["result"].get("artifact_exporter") {
                    ensure!(
                        contribution == &json!({"version":1,"contents":true})
                            && msg["result"].get("exporter").is_none(),
                        "wrong SDK registration"
                    );
                    registered[slot] += 1;
                }
                continue;
            }
            let params = &msg["params"];
            match method {
                "module.init" => {
                    ensure!(
                        params["features"] == json!(["artifact.export.v1"]),
                        "wrong negotiated SDK features"
                    );
                    registrations[slot] += 1;
                }
                "module.shutdown" => shutdowns[slot] += 1,
                "artifact.restore" => {
                    let id = params["delivery"]["delivery_id"]
                        .as_str()
                        .context("missing receipt delivery")?;
                    ensure!(
                        slot == 2 && restored.remove(id).as_ref() == Some(params),
                        "wrong or repeated SDK receipt"
                    );
                }
                "artifact.export" => {
                    let (connection, delivery, read) =
                        exports.next().context("extra SDK upload")?;
                    ensure!(
                        slot == *connection
                            && params
                                .as_object()
                                .is_some_and(|fields| fields.len() == 1 + usize::from(*read))
                            && params.get("delivery") == Some(delivery)
                            && params.get("reader").is_some() == *read
                            && (!read || params["reader"].as_u64().is_some_and(|n| n > 0)),
                        "wrong SDK request, file access or attempt"
                    );
                }
                _ => {}
            }
            if let Some(encoded) = msg["result"].as_str().filter(|s| !s.is_empty()) {
                let (_, data) = chunks.next().context("extra SDK reader bytes")?;
                ensure!(encoded == STANDARD.encode(data), "wrong SDK reader bytes");
            }
        }
        ensure!(
            registrations == [1; 3] && registered == [1; 3] && shutdowns == [1; 3],
            "expected three clean SDK registrations and shutdowns"
        );
        ensure!(
            restored.is_empty() && exports.next().is_none() && chunks.next().is_none(),
            "missing SDK receipt, request or contents"
        );
        Ok(())
    }
}

pub(super) fn verify(
    mode: &str,
    profile: &Path,
    port: u16,
    http: &[Arc<Request>],
    storage: &Archive,
    frames: &[Arc<Frame>],
    mut objects: HashMap<String, Vec<u8>>,
) -> Result<usize> {
    let [plan, report] = offline(profile)?;
    let mut expected = Expected {
        remaining: serde_json::from_slice(&fs::read(profile.join("deliveries.json"))?)?,
        ..Expected::default()
    };
    let mut bucket = 0;
    if !matches!(mode, "off" | "traces") {
        let inventory = matches!(mode, "inventory" | "capture");
        if matches!(mode, "both" | "disable" | "capture") {
            let complete = mode != "disable";
            let id = expected.delivery(
                &plan,
                LANGFUSE,
                true,
                if complete { "Confirmed" } else { "Unknown" },
                1,
            )?;
            let path = format!("approved/manifests/{id}.json");
            let downloaded = objects.remove(&path).context("missing S3 manifest")?;
            let object = complete.then(|| {
                format!(
                    "approved/objects/{}.bin",
                    plan.manifest["version_id"].as_str().unwrap()
                )
            });
            ensure!(
                serde_json::from_slice::<Value>(&downloaded)?
                    == json!({"version":1,"delivery_id":id,"artifact":plan.manifest,
                "coverage":if complete {"verified"}else{"incomplete"},"object_key":object}),
                "incorrect S3 manifest"
            );
            if let Some(key) = object {
                ensure!(
                    objects.remove(&key).as_ref() == Some(&plan.bytes),
                    "changed or missing S3 file"
                );
                bucket = 1;
            }
        }
        if !matches!(mode, "both" | "disable") {
            let progress = if matches!(mode, "change" | "revoke") {
                "Cancelled"
            } else {
                "Confirmed"
            };
            expected.sdk(&plan, port, progress, inventory, false)?;
        }
        let progress = if matches!(mode, "cancel" | "restart" | "change" | "revoke") {
            "Unknown"
        } else {
            "Confirmed"
        };
        expected.sdk(&report, port, progress, inventory, mode == "failure")?;
    }
    ensure!(
        objects.is_empty() && expected.remaining.is_empty(),
        "unrequested object or delivery"
    );
    expected.verify_http(http, storage)?;
    expected.verify_sdk(frames)?;
    Ok(expected.restored.len() + bucket)
}

#[test]
fn restarting_with_a_changed_registration_or_crossed_receipt_fails() {
    let incoming = |connection, direction, value: Value| {
        Arc::new(Frame {
            connection,
            direction,
            bytes: serde_json::to_vec(&value).unwrap(),
        })
    };
    let mut frames = vec![];
    let claim = json!({"delivery":{"delivery_id":"id"}, "receipt":"expected"});
    for connection in 0..3 {
        frames.push(incoming(
            connection,
            Direction::ToSdk,
            json!({"method":"module.init","params":{"features":["artifact.export.v1"]}}),
        ));
        frames.push(incoming(
            connection,
            Direction::FromSdk,
            json!({"result":{"artifact_exporter":{"version":1,"contents":true}}}),
        ));
        if connection == 2 {
            frames.push(incoming(
                connection,
                Direction::ToSdk,
                json!({"method":"artifact.restore","params":claim}),
            ));
        }
        frames.push(incoming(
            connection,
            Direction::ToSdk,
            json!({"method":"module.shutdown"}),
        ));
    }
    let expected = Expected {
        restored: HashMap::from([("id".into(), claim.clone())]),
        ..Expected::default()
    };
    expected.verify_sdk(&frames).unwrap();
    let mut unauthorized = frames.clone();
    unauthorized.insert(
        5,
        incoming(
            1,
            Direction::FromSdk,
            json!({"method":"callback.artifact_read","params":{"handle":7}}),
        ),
    );
    assert!(expected.verify_sdk(&unauthorized).is_err());
    let tamper = |index, frame| {
        let mut changed = frames.clone();
        changed[index] = frame;
        assert!(expected.verify_sdk(&changed).is_err());
    };
    tamper(1, frames[4].clone());
    tamper(
        8,
        incoming(
            1,
            Direction::ToSdk,
            json!({"method":"artifact.restore","params":claim}),
        ),
    );
    tamper(
        8,
        incoming(
            2,
            Direction::ToSdk,
            json!({"method":"artifact.restore","params":{"delivery":{"delivery_id":"id"},"receipt":"wrong"}}),
        ),
    );
    frames.push(frames[8].clone());
    assert!(expected.verify_sdk(&frames).is_err());
}
