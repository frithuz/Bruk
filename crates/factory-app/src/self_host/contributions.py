#!/usr/bin/python3 -I
"""Offline JSON-RPC peer embedded in Bruk Dev's self-host check."""
import json
import os
from pathlib import Path
import sys


def record(event):
    # The launcher checks one start and no surviving PID. Quit can also send SIGTERM.
    assert Path.cwd().parts[-3:] == ("modules", "external", "fixture.parity")
    with Path("../../parity.log").open("a", encoding="utf8") as log:
        print(event, os.getpid(), file=log)


record("start")
hello = json.loads(Path("module.json").read_text(encoding="utf8"))
del hello["entrypoint"]
definitions = {
    "agents": [{"id": "writer", "source": "---\nname: Report writer\nprovider: parity\n---\nWrite a report."}],
    "skills": [{"id": "brief", "source": "Keep it short."}],
    "composites": [{"id": "report", "source": """id: report
initial: Write
states:
  Write:
    invoke:
      id: write
      src: bruk.agent
      input: {agent: fixture.parity/writer, skills: [fixture.parity/brief], prompt: Write a report.}
      onDone: {target: done}
  done: {type: final}
"""}],
    "workflows": [{"id": "summary", "source": """id: summary
meta: {bruk: {name: Run summary}}
initial: Report
states:
  Report:
    invoke: {id: report, src: composite/fixture.parity/report, onDone: {target: done}}
  done: {type: final}
"""}],
}


def respond(method, params):
    if method == "module.hello":
        return hello
    if method == "module.init":
        return {
            "agent_providers": [{"id": "parity", "name": "Reporter", "short_badge": "RP",
                                 "icon": {"kind": "monogram", "text": "RP"}}],
            "issue_sources": [{"id": "board", "name": "Offline board", "badge": "OB"}],
            "step_types": [{"id": "check", "title": "Check report", "monogram": "CR", "writes": False}],
            "commands": True, "views": True, "settings_pane": True, "definitions": definitions,
        }
    if method == "settings.settings_schema":
        field = {"item": "field", "id": "title", "label": "Title", "kind": {"type": "text"}}
        return {"sections": [{"id": "report", "title": "Report", "items": [field]}]}
    if method in ("settings.validate_settings", "issues.validate_settings", "issues.filter_qualifiers"):
        return []
    if method in ("agent.settings_schema", "step.settings_schema", "issues.settings_page", "issues.settings_schema"):
        return {"sections": []}
    if method == "agent.status":
        return {"install": {"state": "installed", "version": "4.2.0"}, "auth": {"state": "signed_in"},
                "available_models": [{"value": "local", "label": "Local reporter"}]}
    if method == "step.execute":
        request = params["request"]
        return {"status": "succeeded", "summary": f'Checked {request["project_name"]}'}
    if method in ("issues.test_and_sync", "issues.list_issues"):
        assert params["project"]["name"] == "fixture"
        return {"source_label": "Offline board", "issues": [
            {"number": 7, "author_trusted": True, "title": "Write report", "url": "https://example.invalid/7"},
        ]}
    if method == "command.run_command":
        request = params["request"]
        return {"message": f'{request["command"]} from {request["source"]}'}
    if method == "view.render_view":
        request = params["request"]
        context = request["context"]
        text = f'{request["view"]} for {context["project"]["name"]}'
        if request["view"] != "project":
            text += f' on {context["step"]["kind"]}'
        return {"nodes": [{"kind": "text", "text": text}]}
    if method == "module.shutdown":
        record("stop")
        return None
    raise NotImplementedError


for line in sys.stdin:
    frame = json.loads(line)
    if frame["method"] == "$/cancelRequest":
        continue
    reply = {"jsonrpc": "2.0", "id": frame["id"]}
    try:
        reply["result"] = respond(frame["method"], frame["params"])
    except NotImplementedError:
        reply["error"] = {"code": -32601, "message": "Method unavailable"}
    print(json.dumps(reply), flush=True)
    if frame["method"] == "module.shutdown":
        break
