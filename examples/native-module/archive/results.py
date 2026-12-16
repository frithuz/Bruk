"""Compare the downloaded copies, SDK calls, local receipts and actual OTLP exports."""

import base64
import json
from pathlib import Path
import subprocess
import sys

import checks
from verify import require

EXAMPLE = Path(__file__).resolve().parents[2] / "artifacts"
SDK = "acme.archive"
LANGFUSE = "bruk.langfuse"


def offline(profile):
    package, = profile.glob("bruk-artifacts-*")
    subprocess.run([sys.executable, "-I", EXAMPLE / "verify-package.py", package], check=True,
                   stdout=subprocess.DEVNULL, cwd=package, timeout=10, env={})
    manifest = (package / "manifest.jsonl").read_bytes()
    plan, report = map(json.loads, manifest.splitlines())
    require(plan["sha256"] == checks.EXPECTED["sha256"]["plan2"] and len(plan["review_refs"]) == 1
            and report["sha256"] == checks.EXPECTED["sha256"]["passed"]
            and plan["run_ref"] == report["run_ref"] and plan["version_id"] != report["version_id"],
            "wrong offline selection")
    require(all(k not in manifest for k in (b"metadata", b"cpu_model", b"credentials", b"PRIVATE-")),
            "unexpected private metadata")
    return [(dict(version_id=row["version_id"], sha256=row["sha256"], byte_count=row["byte_count"]),
             (package / row["file"]).read_bytes()) for row in (plan, report)]


def archives(mode, profile, calls, archive, objects, frames):
    (plan, original), (report, passed) = offline(profile)
    rows = json.loads((profile / "deliveries.json").read_bytes())
    items = {(row["module"], row["version"]): row for row in rows}
    require(len(rows) == len(items), "unrequested delivery")
    expected = []
    files = {}
    uploads = []
    copies = {}
    claims = {}
    inventory = mode in ("inventory", "capture")

    def item(manifest, module, progress, attempts=1):
        version = manifest["version_id"]
        row = items.pop((module, version))
        delivery, sha = row["delivery"], manifest["sha256"]
        require(row == dict(version=version, delivery=delivery, sha256=sha, module=module,
                            contents=module == LANGFUSE or not inventory, progress=progress.capitalize(), attempts=attempts),
                "wrong delivery recipient, retry count, scope or status")
        if module == SDK:
            uploads.extend([(delivery, manifest, not inventory)] * attempts)
            if progress == "confirmed" and not inventory:
                claims[delivery] = f"v1.{delivery}.{version}.{sha}"
        return delivery

    def sdk(manifest, data, progress="confirmed"):
        failure = manifest == report and mode == "failure"
        delivery = item(manifest, SDK, progress, 3 if failure else 1)
        path = "/archive/" + delivery
        record = dict(artifact=manifest, contents=not inventory, version=1)
        chunk = ("PUT", path + "/0", data)
        commit = ("POST", path, record)
        if failure:
            # Explicit refusal, then an accepted chunk and refused commit.
            expected.extend([chunk, chunk, commit])
        if not inventory:
            expected.append(chunk)
        if progress == "confirmed":
            expected.append(commit)
            files[delivery] = record

    if mode in ("off", "traces"):
        require(not items, "unapproved deliveries")
    else:
        if mode in ("both", "capture", "disable"):
            complete = mode != "disable"
            delivery = item(plan, LANGFUSE, "confirmed" if complete else "unknown")
            path = f"approved/manifests/{delivery}.json"
            key = f"approved/objects/{plan['version_id']}.bin" if complete else None
            require(json.loads(objects.pop(path)) == dict(version=1, delivery_id=delivery, artifact=plan,
                    coverage="verified" if complete else "incomplete", object_key=key), "S3 manifest")
            if complete:
                copies[key] = original
            if mode == "capture":
                sdk(plan, original)
        elif mode in ("change", "revoke"):
            item(plan, SDK, "cancelled", 0)
        else:
            sdk(plan, original)
        interrupted = mode in ("cancel", "restart", "change", "revoke")
        sdk(report, passed, "unknown" if interrupted else "confirmed")

    require(not items, "unselected version or recipient")
    restored = [frame["params"] for frame in frames if frame.get("method") == "artifact.restore"]
    require(len(restored) == len(claims)
            and {row["delivery"]["delivery_id"]: row["receipt"] for row in restored} == claims,
            "missing, extra or crossed receipt")
    require(objects == copies, "unexpected S3 contents or replay")
    require(archive.committed == files, "missing or extra HTTP confirmation")
    received = [(method, path, json.loads(data) if method == "POST" else data)
                for method, path, data in calls]
    require(received == expected, "unexpected payload, order or duplicate HTTP request")
    require(not any(frame.get("method", "").startswith("telemetry.") for frame in frames),
            "telemetry handed to the artifact handler")
    sent = [frame["params"] for frame in frames if frame.get("method") == "artifact.export"]
    require([(p["delivery"]["delivery_id"], p["delivery"]["manifest"], "reader" in p)
             for p in sent] == uploads, "unexpected SDK request or file reader")
    # Only the reader callback returns a string to this example. Check the
    # actual bytes, even if the module did not forward them to its receiver.
    chunks = [frame["result"] for frame in frames if isinstance(frame.get("result"), str) and frame["result"]]
    require(chunks == [base64.b64encode(data).decode() for method, _, data in expected if method == "PUT"],
            "unexpected file bytes at SDK")
    return len(claims) + len(copies)


def telemetry(mode, folder, profile, other, private):
    if mode == "traces":
        require(other and all((verb, path, auth) ==
                ("POST", "/api/public/otel/v1/traces", "Bearer TRACE_CANARY")
                for verb, path, auth, _ in other), "expected Langfuse trace delivery only")
        traces = [json.loads(data) for *_, data in other]
        require(all("resourceSpans" in batch for batch in traces), "missing traces")
        checks.privacy(mode, traces, [])
    else:
        require(not other, "unexpected traffic at second destination")
    if mode not in ("logs", "capture"):
        return 0
    batches = list(checks.queries.read(folder.glob("*.jsonl")))
    logs = list(checks.records(batches, "Logs", "logRecords"))
    recorded = json.loads((profile / "receiver.json").read_bytes())
    checks.privacy(mode, batches, recorded)
    payload = json.dumps([batches, recorded])
    require(not any(marker in payload for marker in private), "private data in telemetry")
    require(len(logs) == 27 and len({checks.attrs(log)["bruk.event_id"] for log in logs}) == 27,
            "missing or repeated workflow events")
    for log in logs:
        checks.check_log(log, checks.DEVELOPMENT)
    metadata, = [checks.attrs(log) for log in logs if log["eventName"] == "run.metadata"]
    if mode == "capture":
        require(metadata["bruk.metadata.system.cpu_model"] == "Synthetic large"
                and list(checks.records(batches, "Spans", "spans")) and recorded,
                "missing machine or trace control")
    else:
        require(not recorded and all(list(batch) == ["resourceLogs"] for batch in batches),
                "expected only direct Logs")
    return len(logs)
