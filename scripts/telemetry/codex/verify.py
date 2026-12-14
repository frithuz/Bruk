"""Walk a disposable BRUK-551 Responses log and matching Bruk OTLP capture.

Read JSON lines from calls and collector. Emit only scenario counts and
fingerprints. Use local synthetic fixtures only.
"""

import collections
import hashlib
import json
import pathlib
import sys


def fingerprint(value):
    return hashlib.sha256(value.encode("ascii")).hexdigest()[:12]


def read(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def verify(folder):
    index = {}
    data = (folder / "collector").read_text()
    for marker in ("REPO551", "ERROR551", "HOST551", "RESULT551", "PROMPT551", "ANSWER551"):
        assert marker not in data
    assert not (folder / "otlp").read_text(), "competing route received provider data"
    for row in read(folder / "collector"):
        for resource in row["data"]["resourceSpans"]:
            for scope in resource["scopeSpans"]:
                for span in scope["spans"]:
                    key = span["spanId"]
                    assert key not in index
                    index[key] = span
    counts = collections.Counter()
    turns = {}
    for row in read(folder / "calls"):
        if "traceparent" not in row:
            continue
        label = row["label"]
        if label.startswith("repooff"):
            assert not row["traceparent"]
            counts["off"] += 1
            continue
        _, trace, key, _ = row["traceparent"].split("-")
        path = {}
        while key in index:
            span = index[key]
            assert span["traceId"] == trace and key not in path
            path[key] = span["name"]
            if span["name"] == "agent.turn":
                break
            key = span.get("parentSpanId")
        if path.get(key) != "agent.turn":
            counts["unfinished"] += 1
            continue
        title = label.endswith("_title")
        assert ("model.title" if title else "model.request") in path.values()
        counts["titles" if title else "primary"] += 1
        assert turns.setdefault(label.removesuffix("_title"), (trace, key)) == (trace, key)
    if "lead" in turns:
        assert turns["lead"][0] == turns["helper"][0]
        assert turns["lead"][1] != turns["helper"][1]
        assert turns["first"][0] != turns["resume"][0]
        assert turns["alpha"][0] != turns["beta"][0]
        for label in ("lead", "helper", "tool"):
            trace, key = turns[label]
            usage = sum(
                int(a["value"]["intValue"])
                for a in index[key]["attributes"]
                if a["key"].startswith("bruk.usage.") and a["key"].endswith("_tokens")
            )
            assert usage == {"lead": 360, "helper": 120, "tool": 240}[label]
            print(label, fingerprint(trace), fingerprint(key), usage)
    print(len(index), "unique spans", dict(counts))


if __name__ == "__main__":
    verify(pathlib.Path(sys.argv[1]))
