//! Exercise the packaged Dev desktop and an independently built SDK exporter.
//! Only loopback ports cross the private launcher handshake.
mod delivery;
mod routes;
pub mod viewer;

use std::{
    fs::{self, Permissions},
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use factory_test_support::{
    Direction, Frame, Receiver, Request, Response, SdkBridge, package_example,
};
use serde_json::{Value, json};

use crate::{
    process,
    self_host::{Mode, Snapshot},
};

const CASES: &[&str] = &[
    "off",
    "direct",
    "relay",
    "both",
    "split",
    "stop-relay",
    "stop-direct",
    "denied",
    "busy",
    "slow",
    "offline",
    "cancel",
    "reset",
    "rotate",
];

fn relay(case: &str) -> bool {
    matches!(
        case,
        "relay" | "both" | "split" | "stop-relay" | "stop-direct" | "viewer"
    )
}

/// One JSON object on success. Never print partial results, SDK output, local
/// paths, environment variables or received credentials on failure.
pub fn exercise(snapshot: &Snapshot, timeout: Duration) -> Result<Value> {
    with_relay(timeout, |binary, root| {
        exercise_cases(|case| {
            let requests = observe(snapshot, case, binary, &root.join(case), timeout)?;
            delivery::verify(case, &requests)
        })
    })
}

fn with_relay<T>(timeout: Duration, exercise: impl FnOnce(&Path, &Path) -> Result<T>) -> Result<T> {
    ensure!(!timeout.is_zero(), "invalid telemetry timeout");
    ensure!(!process::cancelled(), "telemetry cancelled");
    let temp = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|_| anyhow!("could not prepare telemetry workspace"))?;
    let package = package_example("relay", temp.path())
        .map_err(|_| anyhow!("could not package telemetry relay"))?;
    let binary = package.folder.join("bin/relay");
    exercise(&binary, temp.path())
}

fn exercise_cases(mut check: impl FnMut(&str) -> Result<Value>) -> Result<Value> {
    let mut result = json!({});
    for &case in CASES {
        result[case] = check(case).map_err(|error| anyhow!("telemetry {case} failed ({error})"))?;
    }
    Ok(result)
}

fn collector(case: &str) -> Result<Receiver> {
    if case == "viewer" {
        return Receiver::listen(0, 1_999_999, |request, _| viewer::reply(request));
    }
    if case == "offline" {
        return Receiver::offline();
    }
    let status = match case {
        "denied" => 401,
        "busy" => 429,
        _ => 200,
    };
    let stall = case == "slow";
    Receiver::listen(0, 8 * 1024 * 1024, move |_, _| {
        let mut response = Response::json(status, &json!({}));
        if stall {
            // The desktop's own bounded drain must finish without a reply.
            response.delay = Duration::from_secs(60);
            response.disconnect = true;
        }
        Ok(response)
    })
}

fn observe(
    snapshot: &Snapshot,
    case: &str,
    binary: &Path,
    home: &Path,
    timeout: Duration,
) -> Result<Vec<Arc<Request>>> {
    ensure!(!process::cancelled(), "cancelled");
    let receiver = collector(case).context("could not start loopback collector")?;
    let collector = receiver.address.port();
    let bridge = if relay(case) {
        fs::create_dir(home).context("could not prepare relay home")?;
        Some(SdkBridge::start(binary, home, 1, timeout).context("could not start SDK bridge")?)
    } else {
        None
    };
    let peer = bridge.as_ref().map_or(collector, |sdk| sdk.address.port());
    snapshot.launch(
        Mode::Telemetry {
            case,
            collector,
            peer,
        },
        timeout,
    )?;
    if case == "slow" {
        receiver.cancel();
    }
    let requests = receiver.into_requests().context("collector failed")?;
    if let Some(bridge) = bridge {
        let frames = bridge.finish().map_err(sdk_failure)?;
        check_sdk(case, &frames, &requests)?;
    }
    Ok(requests)
}

fn sdk_failure(error: anyhow::Error) -> anyhow::Error {
    // ChildError's display includes the local executable path. Only report
    // the bridge's own stage or exit status, never its full source chain.
    if error.is::<factory_types::ChildError>() {
        anyhow!("could not start SDK relay")
    } else {
        anyhow!("SDK relay failed ({error})")
    }
}

fn check_sdk(case: &str, frames: &[Arc<Frame>], requests: &[Arc<Request>]) -> Result<()> {
    let mut exported = false;
    let mut posts = Vec::new();
    for frame in frames {
        let message = frame.json().context("invalid SDK frame")?;
        if frame.direction == Direction::ToSdk {
            // Callback responses and setup requests cross the same boundary
            // as export batches. Inspect the wire and decoded JSON.
            ensure!(
                !delivery::sensitive(&String::from_utf8_lossy(&frame.bytes))
                    && !delivery::sensitive(&message.to_string()),
                "sensitive SDK payload"
            );
            exported |= message["method"] == "telemetry.export";
        }
        if frame.direction == Direction::FromSdk && message["result"]["status"] == "post" {
            posts.push(
                message["result"]["json"]
                    .as_str()
                    .context("invalid SDK post")?
                    .to_owned(),
            );
        }
    }
    ensure!(exported, "no SDK export");
    for request in requests.iter().filter(|r| r.path == "/records") {
        let index = posts
            .iter()
            .position(|post| post.as_bytes() == request.body)
            .context("relay request differs from SDK reply")?;
        posts.swap_remove(index);
    }
    // Stopping a route can discard a prepared post before it reaches HTTP.
    ensure!(
        case == "stop-relay" || posts.is_empty(),
        "missing relay request"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
