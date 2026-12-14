#!/usr/bin/env python3
"""Offline peer for the window tests. State lasts for one activation."""
import json
import os
from pathlib import Path
import sys

hello = json.loads(Path("module.json").read_text(encoding="utf8"))
del hello["entrypoint"]
preview = "No preview"
read = False
pins = {}
import_state = None


def text(value):
    return {"kind": "text", "text": value}


def render(request):
    global import_state
    view, context = request["view"], request["context"]
    if view == "inbox":
        return {"result": {"nodes": [
            text("All caught up" if read else "One unread note"),
            {"kind": "button", "label": "Mark Read", "action_id": "read"},
        ]}}
    project = context["project"]["name"]
    pinned = pins.setdefault(project, set())
    if view == "pins":
        return {"result": {"nodes": [text(f"{project} pins: {len(pinned)}")]}}
    step = context["step"]["name"]
    if view == "task":
        assert context["step"]["kind"] == "agent_task"
        return {"result": {"nodes": [
            {"kind": "toggle", "action_id": "pin", "label": f"Pin {step}", "on": step in pinned},
            {"kind": "button", "action_id": "share", "label": "Share", "disabled": step not in pinned},
        ]}}
    assert view == "history"
    if import_state == "offline":
        import_state = "invalid"
        return {"error": {
            "code": -32000,
            "message": "Raw RPC message",
            "data": {"kind": "other", "message": "Notes service offline"},
        }}
    if import_state == "invalid":
        import_state = "done"
        return {"result": {"nodes": [
            {"kind": "button", "action_id": "Bad ID", "label": "Invalid import"},
        ]}}
    nodes = [text(f"Notes for {step}"), text(f"Pins at last refresh: {len(pinned)}")]
    if import_state == "done":
        nodes.append(text("Imported notes"))
    else:
        nodes.append({"kind": "button", "action_id": "import", "label": "Import Notes"})
    return {"result": {"nodes": nodes}}


def record(name, value):
    with (Path("../..") / name).open("a", encoding="utf8") as log:
        print(json.dumps(value), file=log)


def dispatch(operation, output):
    # Simulate an upstream store that answered before the module died.
    record("posts", operation)
    receipt = {"operation_id": operation, "outcome": {"Completed": output}}
    Path("../../receipt").write_text(json.dumps(receipt), encoding="utf8")
    if Path("../../lose-reply").exists():
        sys.exit(1)


def initialize_storage():
    # The reset fixture issues calls synchronously during init, before registration.
    def host(number, method, **params):
        print(json.dumps({"jsonrpc": "2.0", "id": number, "method": method, "params": params}), flush=True)
        reply = json.loads(sys.stdin.readline())
        assert reply["id"] == number
        return reply["result"]

    for number, method in enumerate(("host.storage.data_dir", "host.storage.cache_dir"), 1):
        with (Path(host(number, method)) / "owner").open("x", encoding="utf8") as file:
            print(os.getpid(), file=file)
    assert host(3, "host.secrets.get", name="token") is None
    host(4, "host.secrets.set", name="token", label="Notes", value=f"fixture-{os.getpid()}")


storage = {"kind": "storage"} in hello["manifest"]["capabilities"]
if storage:
    record("launches", [Path.cwd().name, os.getpid()])


for line in sys.stdin:
    frame = json.loads(line)
    if "method" not in frame:
        # The reply to our refresh can arrive on either side of the next draw.
        assert frame["id"] == 1 and frame["result"] is None
        continue
    method, params = frame["method"], frame["params"]
    if method == "$/cancelRequest":
        continue
    reply = {"jsonrpc": "2.0", "id": frame["id"]}
    # This state lives outside the installation, so each new process sees
    # the same outage. Record only the requests whose count matters.
    if Path("../../outage").exists() and method in ("module.init", "settings.invoke_setting_action"):
        with Path("../../dispatches").open("a", encoding="utf8") as log:
            print(method, file=log)
        print("private diagnostic 8096", file=sys.stderr, flush=True)
        sys.exit(17)
    if method == "module.hello":
        reply["result"] = hello
    elif method == "module.init":
        if storage:
            initialize_storage()
            reply["result"] = {"settings_pane": True}
        elif hello["manifest"]["contributions"].get("agent_providers"):
            agent = json.loads(Path("agent.json").read_text(encoding="utf8"))
            reply["result"] = {"agent_providers": [agent["descriptor"]]}
        elif hello["manifest"]["contributions"].get("step_types"):
            step = json.loads(Path("step.json").read_text(encoding="utf8"))
            reply["result"] = {"step_types": [step["descriptor"]]}
        elif hello["manifest"]["contributions"].get("issue_sources"):
            reply["result"] = {"issue_sources": [{"id": "notes", "name": "Note board", "badge": "NB"}]}
        elif "definitions" in hello["manifest"]["contributions"]:
            reply["result"] = {"definitions": json.loads(Path("definitions.json").read_text(encoding="utf8"))}
        else:
            reply["result"] = {"commands": True, "views": True, "settings_pane": True}
        if "operation.verify" in params["features"]:
            kind = "step" if "step_types" in reply["result"] else "comment"
            reply["result"][kind + "_verifiers"] = ["post" if kind == "step" else "notes"]
            record("activations", kind)
    elif method in ("step.verify", "issues.verify"):
        assert set(params) == {"id", "operation_id"}
        assert params["id"] == ("post" if method == "step.verify" else "notes")
        record("lookups", params)
        receipt = json.loads(Path("../../receipt").read_text(encoding="utf8"))
        reply["result"] = receipt if receipt["operation_id"] == params["operation_id"] else None
    elif method == "agent.settings_schema":
        assert params["id"] == "scribe"
        reply["result"] = {"sections": []}
    elif method == "agent.status":
        assert params["id"] == "scribe"
        reply["result"] = agent["status"]
    elif method == "agent.forget_secrets":
        reply["result"] = None
    elif method == "step.settings_schema":
        assert params["id"] == "post"
        reply["result"] = step["schema"]
    elif method == "step.execute":
        request = params["request"]
        assert params["id"] == "post" and params["log"] > 0
        assert request["project_name"] == "alpha" and request["project_id"] == 1
        assert request["inputs"] == {"channel": "releases"}
        record("attempts", request["attempt"])
        dispatch(request["operation_id"], {
            "status": "completed", "exit_code": 0, "output": "Posted", "reference": "r-1",
        })
        reply["result"] = {"status": "succeeded", "summary": "Posted", "outputs": {"reference": "r-1"}}
    elif method.startswith("issues."):
        assert params["id"] == "notes"
        if method == "issues.comment_for_operation":
            assert params["target"]["number"] == 7 and params["body"] == "Ready"
            dispatch(params["operation_id"], {"status": "completed", "exit_code": 0, "output": "Posted"})
            reply["result"] = None
        elif method in ("issues.settings_schema", "issues.settings_page"):
            reply["result"] = {"sections": []}
        elif method in ("issues.filter_qualifiers", "issues.validate_settings"):
            reply["result"] = []
        elif method in ("issues.list_issues", "issues.test_and_sync"):
            assert params["project"]["name"] == "alpha"
            assert params["filters"] == []
            reply["result"] = {"source_label": "Alpha board", "issues": [
                {"number": 7, "author_trusted": True, "title": "Write a note", "url": "https://example.invalid/7"},
                {"number": 8, "title": "Untrusted note", "url": "https://example.invalid/8"},
            ]}
        else:
            reply["error"] = {"code": -32601, "message": "Method unavailable"}
    elif method == "settings.settings_schema":
        items = [
            {"item": "field", "id": "note", "label": "Note", "kind": {"type": "text"}},
            {"item": "field", "id": "token", "label": "Token", "kind": {"type": "secret_picker"}},
            {"item": "action", "id": "preview", "label": "Preview Note"},
            {"item": "info_row", "id": "result", "label": "Preview", "value": preview},
        ]
        reply["result"] = {"sections": [{"id": "notes", "title": "Notes", "items": items}]}
    elif method == "settings.validate_settings":
        problems = []
        if params["values"].get("note") == "draft":
            problems.append({"field": "note", "message": "is still a draft"})
        reply["result"] = problems
    elif method == "settings.invoke_setting_action":
        assert params["action_id"] == "preview"
        values = params["values"]
        if values.get("token"):
            preview = "Ready to send: " + values["note"]
            reply["result"] = "refresh_schema"
        else:
            reply["error"] = {
                "code": -32000,
                "message": "Raw RPC message",
                "data": {"kind": "invalid_input", "message": "Choose a token first"},
            }
    elif method == "command.run_command":
        request = params["request"]
        context = request["context"]
        origin = f'{request["source"]} on {context["view"]}'
        if request["command"] == "report":
            origin += f' for {context["project"]["name"]} ({context["run_state"]})'
        reply["result"] = {"message": f'{request["command"]} from {origin}'}
    elif method == "view.render_view":
        reply.update(render(params["request"]))
    elif method == "view.on_view_action":
        action = params["request"]
        control = action["view_id"], action["action_id"]
        if control == ("task", "pin"):
            assert action["value"] == {"kind": "toggle", "on": True}
            step = action["context"]["step"]["name"]
            pins[action["context"]["project"]["name"]].add(step)
            print(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "host.ui_refresh.refresh_view",
                              "params": {"view": "pins"}}), flush=True)
            reply["result"] = {"message": f"Pinned {step}"}
        elif control == ("task", "share"):
            assert action["value"] == {"kind": "press"}
            step = action["context"]["step"]["name"]
            assert step in pins[action["context"]["project"]["name"]]
            reply["result"] = {"document": {"nodes": [text(f"Shared {step}")]}}
        elif control == ("history", "import"):
            assert action["value"] == {"kind": "press"}
            import_state = "offline"
            reply["result"] = {}
        else:
            assert control == ("inbox", "read")
            assert action["value"] == {"kind": "press"}
            read = True
            reply["result"] = {"message": "Marked as read"}
    elif method == "module.shutdown":
        reply["result"] = None
    else:
        reply["error"] = {"code": -32601, "message": "Method unavailable"}
    print(json.dumps(reply), flush=True)
    if method == "module.shutdown":
        break
