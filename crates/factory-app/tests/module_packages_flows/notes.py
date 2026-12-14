#!/usr/bin/env python3
"""Offline peer for the window tests. State lasts for one activation."""
import json
from pathlib import Path
import sys

hello = json.loads(Path("module.json").read_text(encoding="utf8"))
del hello["entrypoint"]
preview = "No preview"
read = False

for line in sys.stdin:
    frame = json.loads(line)
    method, params = frame["method"], frame["params"]
    if method == "$/cancelRequest":
        continue
    reply = {"jsonrpc": "2.0", "id": frame["id"]}
    if method == "module.hello":
        reply["result"] = hello
    elif method == "module.init":
        reply["result"] = {"commands": True, "views": True, "settings_pane": True}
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
        assert params["request"]["view"] == "inbox"
        reply["result"] = {"nodes": [
            {"kind": "text", "text": "All caught up" if read else "One unread note"},
            {"kind": "button", "label": "Mark Read", "action_id": "read"},
        ]}
    elif method == "view.on_view_action":
        action = params["request"]
        assert action["view_id"] == "inbox" and action["action_id"] == "read"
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
