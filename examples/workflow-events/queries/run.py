"""Import compatibility for the Collector checks and query tests."""

import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory


REPORTS = ("reviewers", "red_tests", "plans", "costs", "rework", "criteria",
           "divergence", "durations", "waits", "trends")


def read(paths):
    for path in paths:
        with path.open() as stream:
            for line in stream:
                if line.strip():
                    yield json.loads(line)


def query(batches, reports=REPORTS):
    with TemporaryDirectory() as folder:
        capture = Path(folder) / "capture.jsonl"
        with capture.open("w") as stream:
            for batch in batches:
                print(json.dumps(batch), file=stream)
        command = ["bash", Path(__file__).with_name("run.sh"), capture]
        result = json.loads(subprocess.check_output(command, timeout=30))
        for name in reports:
            if name not in result:
                result.update(json.loads(subprocess.check_output(
                    [*command, "--view", name], timeout=30)))
        return {name: result[name] for name in ("duplicates", *reports)}
