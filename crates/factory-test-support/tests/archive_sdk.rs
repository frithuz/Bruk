//! Exercise the installed Archive entrypoint over stdio with synthetic
//! settings, a single-use file reader and an in-memory HTTP destination.
#[path = "support/stdio.rs"]
mod stdio;

use std::{env, fs, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use factory_module_api::{HostInfo, artifact::FEATURE};
use factory_module_protocol::{Hello, Init, Offer, Registration};
use factory_test_support::{Archive, interrupt, package_example};
use serde_json::{Value, json};
use stdio::Host;

const ID: &str = "40dd267f-20a5-4447-aa39-62c33beeef0b";
const VERSION: &str = "18414684-11e6-4c79-ba21-8bc14489c76c";
// 00..ff repeated 256 times, followed by the four UTF-8 bytes of "tail".
const SHA: &str = "5e47e08112fb678d5a722687b2f75a8e807315037455336b5961d942f7ece1f5";

fn delivery() -> Value {
    json!({
        "version":1,"delivery_id":ID,
        "destination":{"id":"loopback.4320","label":"Test archive on port 4320",
                       "endpoint":"http://127.0.0.1:4320/archive"},
        "manifest":{"version_id":VERSION,"byte_count":65540,"sha256":SHA},
    })
}

fn receipt() -> String {
    format!("v1.{ID}.{VERSION}.{SHA}")
}

fn initialize(host: &mut Host, reviewed: &Hello) -> Result<()> {
    let offer = Offer::default();
    host.begin("module.hello", json!(offer))?;
    let reply = host.reply()?;
    ensure!(
        reply == json!(reviewed),
        "startup declaration differs from package"
    );
    let selected = offer.verify(reviewed, &serde_json::from_value(reply)?)?;
    ensure!(
        selected.features == [FEATURE],
        "artifact.export.v1 was not negotiated"
    );
    let init = Init {
        selected,
        host: HostInfo::new("1.0.0"),
    };
    host.begin("module.init", json!(init))?;
    let reply = host.reply()?;
    ensure!(
        reply["artifact_exporter"] == json!({"version":1,"contents":true}),
        "incorrect archive registration"
    );
    let registration: Registration = serde_json::from_value(reply)?;
    registration.check(&reviewed.manifest, &init.selected)?;
    Ok(())
}

fn settings(host: &mut Host, port: &str) -> Result<()> {
    host.callback(
        "host.settings.load",
        json!({"scope":{"scope":"global"}}),
        json!({"port":port}),
    )
}

fn read(host: &mut Host, chunk: &[u8]) -> Result<()> {
    host.callback(
        "callback.artifact_read",
        json!({"handle":7, "value":{}}),
        json!(STANDARD.encode(chunk)),
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Case {
    ChangedPort,
    Inventory,
    Empty,
    MissingTail,
    WrongDigest,
    Busy,
    RefusedCommit,
    BadAcknowledgement,
    Complete,
}

fn http(
    host: &mut Host,
    archive: &mut Archive,
    case: Case,
    offset: Option<usize>,
    bytes: &[u8],
) -> Result<()> {
    let (method, path, headers) = match offset {
        Some(start) => ("PUT", format!("/archive/{ID}/{start}"), json!({})),
        None => (
            "POST",
            format!("/archive/{ID}"),
            json!({"Content-Type":"application/json"}),
        ),
    };
    let url = format!("http://127.0.0.1:4320{path}");
    let params = json!({"request":{"method":method, "url":url, "headers":headers,
        "body":bytes, "timeout_secs":10, "max_bytes":128}});
    let (status, body) = match (case, offset) {
        (Case::Busy, Some(0)) => (503, vec![]),
        (Case::RefusedCommit, None) => (403, vec![]),
        _ => {
            // Only this exact request can receive the simulated response.
            let response = archive.accept(method, &path, bytes).0;
            if offset.is_some() {
                ensure!(
                    response.status == 204 && response.body.is_empty(),
                    "staging failed"
                );
            } else {
                ensure!(
                    response.status == 201 && response.body == SHA.as_bytes(),
                    "commit failed"
                );
            }
            let body = if case == Case::BadAcknowledgement && offset.is_none() {
                b"wrong".to_vec()
            } else {
                response.body
            };
            (response.status, body)
        }
    };
    host.callback(
        "host.http.send",
        params,
        json!({"status":status, "body":body,"headers":{}, "final_url":url}),
    )
    .with_context(|| format!("unexpected {method} at offset {offset:?}"))
}

fn export(host: &mut Host, archive: &mut Archive, case: Case, first: &[u8]) -> Result<()> {
    let contents = case != Case::Inventory;
    let mut params = json!({"delivery":delivery()});
    if contents {
        params["reader"] = json!(7);
    }
    host.begin("artifact.export", params)?;
    settings(
        host,
        if case == Case::ChangedPort {
            "4321"
        } else {
            "4320"
        },
    )?;
    if contents && case != Case::ChangedPort {
        if case == Case::Empty {
            read(host, b"")?;
        } else {
            read(host, first)?;
            http(host, archive, case, Some(0), first)?;
            if case != Case::Busy {
                if case != Case::MissingTail {
                    let tail = if case == Case::WrongDigest {
                        b"fail"
                    } else {
                        b"tail"
                    };
                    read(host, tail)?;
                    http(host, archive, case, Some(65536), tail)?;
                }
                read(host, b"")?;
            }
        }
    }
    if matches!(
        case,
        Case::Inventory | Case::RefusedCommit | Case::BadAcknowledgement | Case::Complete
    ) {
        // The standalone example serializes sorted keys even when the host's
        // workspace build enables serde_json's preserve_order feature.
        let mut body = json!({"version":1,"artifact":delivery()["manifest"],"contents":contents});
        body.sort_all_objects();
        http(host, archive, case, None, &serde_json::to_vec(&body)?)?;
    }
    let expected = match case {
        Case::ChangedPort | Case::Empty => json!({"status":"rejected"}),
        Case::Inventory => json!({"status":"confirmed"}),
        Case::MissingTail | Case::WrongDigest | Case::RefusedCommit => json!({"status":"partial"}),
        Case::Busy => json!({"status":"retryable"}),
        Case::BadAcknowledgement => json!({"status":"unknown"}),
        Case::Complete => json!({"status":"confirmed","receipt":receipt()}),
    };
    ensure!(
        host.reply()? == expected,
        "unexpected delivery outcome or receipt"
    );
    Ok(())
}

fn exercise(host: &mut Host, reviewed: &Hello) -> Result<()> {
    initialize(host, reviewed).context("negotiate the archive contribution")?;
    for (port, expected) in [
        ("", Value::Null),
        ("4320", delivery()["destination"].clone()),
    ] {
        host.begin("artifact.destination", json!({}))?;
        settings(host, port)?;
        ensure!(host.reply()? == expected, "unexpected destination");
    }
    let first: Vec<u8> = (0..=255).cycle().take(65536).collect();
    for case in [
        Case::ChangedPort,
        Case::Inventory,
        Case::Empty,
        Case::MissingTail,
        Case::WrongDigest,
    ] {
        export(host, &mut Archive::default(), case, &first).with_context(|| format!("{case:?}"))?;
    }
    // Retry with the same delivery ID after a 503, a refused commit and an
    // ambiguous acknowledgement. All previously accepted bytes must agree.
    let mut archive = Archive::default();
    for case in [
        Case::Busy,
        Case::RefusedCommit,
        Case::BadAcknowledgement,
        Case::Complete,
    ] {
        export(host, &mut archive, case, &first).with_context(|| format!("{case:?}"))?;
    }
    ensure!(archive.committed().count() == 1, "duplicate commit");
    for (port, saved, valid) in [
        ("4320", receipt(), true),
        ("4321", receipt(), false),
        ("4320", format!("{}wrong", receipt()), false),
    ] {
        host.begin(
            "artifact.restore",
            json!({"delivery":delivery(), "receipt":saved}),
        )?;
        settings(host, port)?;
        if valid {
            ensure!(host.reply()?.is_null(), "could not restore saved receipt");
        } else {
            host.refused(-32000)
                .context("accepted mismatched destination or receipt")?;
        }
    }
    host.begin("module.shutdown", json!({}))?;
    ensure!(host.reply()?.is_null(), "archive shutdown failed");
    Ok(())
}

fn check_package(package: &Path) -> Result<()> {
    for entry in ["module.json", "bin", "bin/archive"] {
        ensure!(
            !package.join(entry).symlink_metadata()?.is_symlink(),
            "linked archive entry"
        );
    }
    let path = package.join("module.json");
    ensure!(
        path.is_file() && path.metadata()?.len() <= 65536,
        "invalid package declaration"
    );
    let declaration: Value = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(
        declaration["entrypoint"] == "bin/archive"
            && declaration["manifest"]["id"] == "acme.archive"
            && declaration["required_features"] == json!([FEATURE]),
        "unexpected archive package"
    );
    let reviewed: Hello = serde_json::from_value(declaration)?;
    let binary = package.join("bin/archive");
    ensure!(binary.is_file(), "missing packaged executable");
    stdio::exercise(&binary, Duration::from_secs(30), |host| {
        exercise(host, &reviewed)
    })
}

#[test]
#[ignore = "pnpm module:archive builds a separate, locked SDK workspace"]
fn packaged_archive_over_stdio() -> Result<()> {
    interrupt::listen_for_cancellation()?;
    if let Some(path) = env::var_os("BRUK_TEST_ARCHIVE") {
        return check_package(Path::new(&path));
    }
    let temp = tempfile::tempdir()?;
    check_package(&package_example("archive", temp.path())?.folder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, time::Instant};

    fn run_fixture(
        script: &str,
        timeout: Duration,
        check: impl FnOnce(&mut Host) -> Result<()> + Send,
    ) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Archive fixture");
        fs::write(
            &path,
            format!("#!/bin/sh\nset -eu\nIFS= read -r request\n{script}\n"),
        )?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        stdio::exercise(&path, timeout, |host| {
            host.begin("artifact.export", json!({}))?;
            check(host)
        })
    }

    #[test]
    fn host_refuses_unrequested_services_changed_bytes_and_extra_frames() {
        for (script, reason) in [
            (
                r#"echo '{"jsonrpc":"2.0","id":1,"method":"host.secrets.get","params":{}}'"#,
                "expected host.http.send",
            ),
            (
                r#"echo '{"jsonrpc":"2.0","id":1,"method":"host.http.send","params":{"request":{"body":[9]}}}'"#,
                "expected host.http.send",
            ),
            (
                r#"echo '{"jsonrpc":"2.0","id":1,"method":"host.http.send","params":{"request":{"body":[1]}}}'
IFS= read -r reply
echo '{"jsonrpc":"2.0","id":1,"result":null}'
echo 'PRIVATE_CANARY'"#,
                "extra SDK output",
            ),
            (r#"echo 'PRIVATE_CANARY'"#, "invalid SDK JSON"),
        ] {
            let failure = run_fixture(script, Duration::from_secs(3), |host| {
                host.callback(
                    "host.http.send",
                    json!({"request":{"body":[1]}}),
                    Value::Null,
                )?;
                host.reply()?;
                Ok(())
            })
            .unwrap_err();
            assert!(failure.to_string().contains(reason), "{failure:#}");
            assert!(!format!("{failure:#}").contains("PRIVATE_CANARY"));
        }
    }

    #[test]
    fn held_pipes_and_stalled_exchanges_are_bounded() {
        for ending in ["wait", "exit 0"] {
            let start = Instant::now();
            let result = run_fixture(
                &format!("trap '' TERM\n/bin/sleep 30 &\n{ending}"),
                Duration::from_millis(600),
                |host| {
                    host.reply()?;
                    Ok(())
                },
            );
            assert!(result.is_err(), "{ending}");
            assert!(start.elapsed() < Duration::from_secs(4), "{ending}");
        }
    }
}
