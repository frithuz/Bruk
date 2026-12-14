#!/usr/bin/env python3
"""Check Stop attribution using BRUK-552's sanitized comparison or a new run."""

import argparse
import json
from pathlib import Path


def stops(session):
    return [hook for hook in session["hooks"] if hook["name"] == "Stop"]


def check(cases):
    def one(case):
        (session,) = cases[case]["sessions"]
        return session

    for case, tokens in (
        ("fail", None), ("broken", None), ("quota", None), ("toolcut", 120),
        ("quote", 120), ("retry", 120), ("tool", 352),
    ):
        session = one(case)
        assert session["stop"] == ["end_turn"] and session["acpUsage"] == [tokens], case
        (stop,) = stops(session)
        failed = case in ("fail", "broken", "quota", "toolcut")
        assert stop["reason"] == ("ERROR" if failed else "NO_TOOL_CALL"), case
        assert stop["hasError"] is failed and stop["promptMarker"], case

    assert one("cancel")["stop"] == ["cancelled"] and not stops(one("cancel"))
    assert one("readonly")["acpUsage"] == [120] and not one("readonly")["hooks"]
    lead, helper = cases["lead"]["sessions"]
    assert lead["acpUsage"] == [360] and stops(lead)[0]["reason"] == "NO_TOOL_CALL"
    assert helper["acpUsage"] == [120] and not helper["hooks"]

    # Count network attempts at the loopback server, never from invocation pairs.
    for case, attempts in (("retry", 2), ("quota", 9)):
        assert cases[case]["modelAttempts"] == attempts
        hooks = [hook["name"] for hook in one(case)["hooks"]]
        assert hooks.count("PreInvocation") == 1
        assert hooks.count("PostInvocation") == (1 if case == "retry" else 0)
    hooks = [hook["name"] for hook in one("tool")["hooks"]]
    assert hooks.index("PreInvocation") < hooks.index("PostToolUse") < hooks.index("PostInvocation")

    # Same conversation and identical retained Stop fields after reopening.
    session = one("reopen")
    assert session["open"] == ["session/new", "session/resume"]
    assert session["acpUsage"] == [120, 120]
    original, resumed = stops(session)
    assert original == resumed
    assert original["executionNum"] == 0
    assert [h["invocationNum"] for h in session["hooks"] if h["name"] == "PreInvocation"] == [0, 0]

    # In the absence of a session binding even two concurrent turns collide.
    left, right = cases["parallel"]["sessions"]
    assert left["alias"] != right["alias"]
    assert left["acpUsage"] == right["acpUsage"] == [120]
    assert len(stops(left)) == 1 and stops(left) == stops(right)
    print("Stop distinguishes a quoted warning, but the retained fields cannot reject replay.")


def main():
    if not __debug__:
        raise SystemExit("Run without -O so checks are enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("measurements", type=Path, nargs="?",
                        default=Path(__file__).with_name("workspace-1.5.30.json"),
                        help="BRUK-552 detail measurements (.md or .json)")
    args = parser.parse_args()
    source = args.measurements.read_text()
    if source.startswith("#"):
        source = source.split("```json\n", 1)[1].split("\n```", 1)[0]
    report = json.loads(source)
    assert report["version"] == "1.5.30"
    check((report.get("workspaceHooks") or report["profileHooks"])["cases"])


if __name__ == "__main__":
    main()
