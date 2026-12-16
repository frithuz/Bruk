#!/usr/bin/env python3
"""Run the archive's SDK protocol checks without sockets, Bruk or a bucket."""

import argparse
import base64
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

from receive import Archive

ROOT = Path(__file__).resolve().parents[3]
DEST = dict(id="loopback.4320", label="Test archive on port 4320", endpoint="http://127.0.0.1:4320/archive")
ID = "40dd267f-20a5-4447-aa39-62c33beeef0b"
URL = f"{DEST['endpoint']}/{ID}"
DATA = bytes(range(256)) * 256 + b"tail"
SHA = hashlib.sha256(DATA).hexdigest()
VERSION = "18414684-11e6-4c79-ba21-8bc14489c76c"
ITEM = dict(version=1, delivery_id=ID, destination=DEST,
            manifest=dict(version_id=VERSION, byte_count=len(DATA), sha256=SHA))
RECEIPT = f"v1.{ID}.{VERSION}.{SHA}"


def load(port="4320"):
    return dict(method="host.settings.load", params={"scope": {"scope": "global"}},
                result={"port": port})


def read(data):
    return dict(method="callback.artifact_read", params={"handle": 7, "value": {}},
                result=base64.b64encode(data).decode())


def send(method, url, data, status, body=b""):
    headers = {"Content-Type": "application/json"} if method == "POST" else {}
    request = dict(method=method, url=url, body=list(data), headers=headers,
                   timeout_secs=10, max_bytes=128)
    return dict(method="host.http.send", params={"request": request},
                result=dict(status=status, headers={}, body=list(body), final_url=url))


def commit(contents, status=201, digest=SHA):
    payload = dict(version=1, artifact=ITEM["manifest"], contents=contents)
    data = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode()
    return send("POST", URL, data, status, digest.encode())


def export(callbacks, status, contents=True):
    result = dict(status=status)
    params = {"delivery": ITEM}
    if contents:
        params["reader"] = 7
        if status == "confirmed":
            result["receipt"] = RECEIPT
    return dict(method="artifact.export", params=params, callbacks=callbacks, result=result)


def check_receiver():
    archive = Archive()
    path = "/archive/" + ID
    payload = json.dumps(dict(version=1, artifact=ITEM["manifest"], contents=True)).encode()
    # Duplicate chunks must be identical. A missing tail, changed first
    # chunk or inventory referring to staged contents must not commit.
    for method, suffix, body, status in [
        ("PUT", "/0", DATA[:-4], 204),
        ("PUT", "/0", b"wrong", 409),
        ("POST", "", payload, 409),
        ("PUT", "/0", DATA[:-4], 204),
        ("PUT", "/65536", DATA[-4:], 204),
        ("POST", "", payload.replace(b"true", b"false"), 409),
        ("POST", "", payload, 201),
        ("POST", "", payload, 201),
    ]:
        response = archive.accept(method, path + suffix, body)
        if response != (status, SHA.encode() if status == 201 else b""):
            raise ValueError("receiver accepted inconsistent bytes or refused an identical retry")


def check(package):
    check_receiver()
    chunks = [load(), read(DATA[:-4]), send("PUT", URL + "/0", DATA[:-4], 204),
              read(DATA[-4:]), send("PUT", URL + "/65536", DATA[-4:], 204), read(b"")]
    steps = [
        dict(method="artifact.destination", params={}, callbacks=[load("")], result=None),
        dict(method="artifact.destination", params={}, callbacks=[load()], result=DEST),
        export([load("4321")], "rejected"),
        export([load(), commit(False)], "confirmed", False),
        # Early EOF is a failed read. After an acknowledged chunk the
        # receiver already holds part of the file.
        export([load(), read(b"")], "rejected"),
        export([*chunks[:3], read(b"")], "partial"),
        export([load(), read(DATA[:-4]), send("PUT", URL + "/0", DATA[:-4], 503)], "retryable"),
        export([*chunks, commit(True, 403, "")], "partial"),
        export([*chunks, commit(True, digest="wrong")], "unknown"),
        export([*chunks, commit(True)], "confirmed"),
        dict(method="artifact.restore", params=dict(delivery=ITEM, receipt=RECEIPT),
             callbacks=[load()], result=None),
        dict(method="artifact.restore", params=dict(delivery=ITEM, receipt=RECEIPT),
             callbacks=[load("4321")], error=-32000),
        dict(method="artifact.restore", params=dict(delivery=ITEM, receipt=RECEIPT + "wrong"),
             callbacks=[load()], error=-32000),
    ]
    with tempfile.TemporaryDirectory() as tmp:
        scenario = Path(tmp) / "scenario.json"
        scenario.write_text(json.dumps(dict(features=["artifact.export.v1"], steps=steps)))
        subprocess.run(["node", ROOT / "scripts/module-conformance.mjs", package,
                        "--scenario", scenario], check=True, timeout=60)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path)
    check(parser.parse_args().package)
