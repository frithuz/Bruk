"""Exercise the development or packaged executable over pipes, outside the checkout."""
import json
import os
from pathlib import Path
import re
import signal
import sqlite3
import subprocess
import sys
import tempfile
import unittest


class Client:
    def __init__(self, cwd, *flags):
        self.cwd = Path(cwd)
        self.home = self.cwd / "home"
        self.env = dict(os.environ, HOME=str(cwd), CFFIXED_USER_HOME=str(cwd), BRUK_HOME=str(self.home))
        self.proc = subprocess.Popen(
            [binary, "mcp", *flags], cwd=cwd, env=self.env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        self.serial = 0

    def send(self, method, params, **fields):
        message = dict(jsonrpc="2.0", method=method, params=params, **fields)
        self.proc.stdin.write(json.dumps(message).encode() + b"\n")
        self.proc.stdin.flush()

    def request(self, method, **params):
        self.serial += 1
        self.send(method, params, id=self.serial)
        message = json.loads(self.proc.stdout.readline())
        assert message["jsonrpc"] == "2.0" and message["id"] == self.serial, message
        return message

    def initialize(self):
        info = self.request("initialize", protocolVersion="2025-11-25", capabilities={},
                            clientInfo=dict(name="test", version="1"))["result"]
        self.send("notifications/initialized", {})
        return info

    def call(self, name, **arguments):
        result = self.request("tools/call", name=name, arguments=arguments)["result"]
        assert not result.get("isError"), result
        return result["structuredContent"]

    def chart(self, name):
        return self.call("get_example", id="manual/workflows/statecharts/" + name)["yaml"]

    def rejects(self, name, **arguments):
        result = self.request("tools/call", name=name, arguments=arguments)
        assert "error" in result or result["result"]["isError"], result

    def close(self):
        self.proc.stdin.close()
        try:
            status = self.proc.wait(10)
        finally:
            if self.proc.poll() is None:
                self.proc.kill()
                self.proc.wait()
        err = self.proc.stderr.read()
        assert status == 0 and not err, (status, err)
        assert not self.proc.stdout.read()
        self.proc.stdout.close()
        self.proc.stderr.close()


class Protocol(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.client = Client(tmp.name)
        self.addCleanup(self.check_exit)
        self.info = self.client.initialize()
        self.tools = self.client.request("tools/list")["result"]["tools"]

    def check_exit(self):
        self.client.close()
        self.assertFalse(self.client.home.exists())

    def test_protocol(self):
        self.assertEqual(self.info["serverInfo"], {"name": "bruk-help", "version": version})
        self.assertIn("tools", self.info["capabilities"])
        for tool in self.tools:
            self.assertTrue(tool["annotations"]["readOnlyHint"])
            self.assertFalse(tool["annotations"]["openWorldHint"])
            self.assertEqual(tool["inputSchema"]["type"], "object")
            self.client.rejects(tool["name"], unexpected="SENTINEL")
        self.client.rejects("unknown")
        self.client.send("notifications/cancelled", {"requestId": 99})
        self.assertIn("result", self.client.request("ping"))
        bad = subprocess.run([binary, "mcp", "--http", "SENTINEL"], cwd=self.client.cwd, env=self.client.env,
                             timeout=10, capture_output=True)
        self.assertEqual(bad.returncode, 2)
        self.assertFalse(bad.stdout)
        self.assertNotIn(b"SENTINEL", bad.stderr)
        self.client.proc.stdin.write(b'SENTINEL\n' + b'SENTINEL' * 36000 + b'\n')
        self.client.proc.stdin.flush()
        self.assertIn("result", self.client.request("ping"))

    def test_resources(self):
        resources = self.client.request("resources/list")["result"]["resources"]
        pages = {r["uri"]: r for r in resources}
        root = Path(__file__).resolve().parents[1] / "man"
        sources = [p for p in root.rglob("*.md") if p.name != "AGENTS.md" and not p.is_symlink()]
        self.assertEqual(len(sources), len(pages))
        for path in sources:
            key = (path.parent if path.name == "README.md" else path.with_suffix("")).relative_to(root)
            uri = "bruk://manual/" + ("index" if str(key) == "." else str(key))
            self.assertEqual(pages[uri]["description"], "Bruk " + version)
            result = self.client.request("resources/read", uri=uri)["result"]["contents"][0]
            self.assertEqual(result["mimeType"], "text/markdown")
            self.assertEqual(result["text"].encode(), path.read_bytes())
        for uri in ["file:///tmp/x", "bruk://manual/../docs", "bruk://manual/missing",
                    "bruk://manual/AGENTS", "bruk://manual/docs/architecture"]:
            self.assertIn("error", self.client.request("resources/read", uri=uri))

    def directory(self, key):
        entries, offset = [], 0
        while offset is not None:
            directory = self.client.call("list_docs", page_id=key, limit=5, offset=offset)
            entries.extend((item["type"], item.get("section_id", item["page_id"]))
                           for item in directory["entries"])
            offset = directory["next_offset"]
        return entries

    def test_installed_manual(self):
        # Get expectations directly from the Rust catalog the reader uses.
        # Only the client needs a checkout. The server has already started
        # in a disposable directory without a Bruk folder.
        catalog = json.loads(subprocess.check_output([
            "cargo", "run", "--quiet", "--locked", "--offline", "-p", "factory-manual",
            "--example", "manual_catalog", "--", "intake settings",
            "How do I retry a failed check?", "onDone", "ONDONE", "zzzzznotfound",
        ], cwd=Path(__file__).resolve().parents[1]))
        for query, expected in catalog["queries"].items():
            hits = self.client.call("search_docs", query=query, limit=8)["matches"]
            self.assertEqual([(h["page_id"], h["section_id"], h["excerpt"]) for h in hits],
                             [tuple(hit) for hit in expected])

        resources = self.client.request("resources/list")["result"]["resources"]
        self.assertEqual([r["uri"] for r in resources], [p["uri"] for p in catalog["pages"]])
        for page in catalog["pages"]:
            key = page["id"]
            resource = self.client.request("resources/read", uri=page["uri"])["result"]["contents"][0]
            source = page["markdown"].encode()
            self.assertEqual(resource["text"].encode(), source)
            self.assertEqual(self.directory(key), [("page", child) for child in page["children"]] +
                             [("heading", h[0]) for h in page["headings"]])
            for section, start, end, uri in page["headings"]:
                chunks, offset = [], 0
                while offset is not None:
                    part = self.client.call("read_docs", page_id=key, section_id=section, offset=offset)
                    self.assertEqual(part["uri"] + "#" + part["section_id"], uri)
                    chunks.append(part["markdown"])
                    offset = part["next_offset"]
                self.assertEqual("".join(chunks).encode(), source[start:end], uri)

    def test_search(self):
        def find(q):
            return self.client.call("search_docs", query=q, limit=5)["matches"]
        targets = {(m["page_id"], m["section_id"]) for m in find("Intake settings")}
        self.assertIn(("projects/issues", "intake"), targets)
        answer = self.client.call("read_docs", page_id="projects/issues", section_id="intake")
        self.assertIn("## Intake", answer["markdown"])
        self.assertEqual(find("zzzzznotfound"), [])
        self.assertEqual(find("retry-check")[0]["section_id"], "failure-and-bounded-retries")
        self.assertEqual(find("onDone"), find("ONDONE"))
        hits = find("How do I retry a failed check?")
        self.assertTrue({"retry-step-on-a-failed-run", "failure-and-bounded-retries"}
                        <= {m["section_id"] for m in hits})
        self.client.rejects("search_docs", query="")
        self.client.rejects("search_docs", query="abc", limit=26)

    def test_list_docs(self):
        seen = set()
        def visit(key):
            self.assertNotIn(key, seen)
            seen.add(key)
            offset = 0
            while offset is not None:
                page = self.client.call("list_docs", page_id=key, limit=5, offset=offset)
                for item in page["entries"]:
                    if item["type"] == "page":
                        self.assertEqual(item["parent"], key)
                        visit(item["page_id"])
                offset = page["next_offset"]
        visit("index")
        self.assertIn("modules/agent-providers", seen)
        self.assertEqual(seen, {r["name"] for r in self.client.request("resources/list")["result"]["resources"]})
        self.client.rejects("list_docs", page_id="missing")

    def test_read_docs(self):
        key = "workflows/statecharts"
        def read(**selection):
            text, offset = "", 0
            while offset is not None:
                result = self.client.call("read_docs", offset=offset, **selection)
                text += result["markdown"]
                offset = result["next_offset"]
            return text
        source = self.client.request("resources/read", uri="bruk://manual/" + key)["result"]["contents"][0]["text"]
        self.assertEqual(source, read(page_id=key))
        for section, example in [("approval-and-waiting-cycles", "revision"), ("failure-and-bounded-retries", "retry-check")]:
            passage = read(page_id=key, section_id=section)
            self.assertIn("id: " + example, passage)
            self.assertIn(passage, source)
        parent = read(page_id="workflows", section_id="parallel-blocks")
        child = read(page_id="workflows", section_id="when-lanes-conflict")
        self.assertEqual(parent.count(child), 1)
        self.client.rejects("read_docs", page_id=key, section_id="intake")
        self.client.rejects("read_docs", page_id="../docs")

    def test_list_operations(self):
        ops = self.client.call("list_operations")["operations"]
        names = [op["src"] for op in ops]
        self.assertEqual(names, sorted(set(names)))
        self.assertTrue({"bruk.agent", "bruk.shell", "bruk.gate", "composite/fix-until-tests-pass",
                         "module/bruk.openrouter/model_call"} <= set(names))
        self.assertFalse(self.client.call("list_operations", namespace="absent")["operations"])
        self.assertTrue(self.client.call("list_operations", kind="module")["operations"])

    def test_describe_operation(self):
        def describe(src):
            return self.client.call("describe_operation", src=src)
        shell = describe("bruk.shell")
        self.assertEqual(shell["inputs"]["command"]["binding"], "Command")
        self.assertTrue(shell["inputs"]["command"]["port"]["required"])
        self.assertEqual(shell["inputs"]["env"]["binding"], "Expression")
        self.assertIn("choice", describe("bruk.gate")["outputs"])
        self.assertIn("plan", describe("composite/fix-until-tests-pass")["inputs"])
        self.assertTrue(describe("module/bruk.openrouter/model_call")["inputs"])
        self.client.rejects("describe_operation", src="missing")

    def test_list_examples(self):
        examples = self.client.call("list_examples")["examples"]
        ids = [e["id"] for e in examples]
        self.assertEqual(ids, sorted(set(ids)))
        kinds = {e["kind"] for e in examples}
        self.assertEqual(kinds, {"manual", "workflow", "composite"})
        for kind in sorted(kinds):
            entries = self.client.call("list_examples", kind=kind)["examples"]
            self.assertEqual(entries, [e for e in examples if e["kind"] == kind])
        for key in ["revision", "reviews", "retry-check", "plan_review"]:
            self.assertIn("manual/workflows/statecharts/" + key, ids)
        for key in ["fix-issue", "local-feature", "review-pr"]:
            self.assertIn("workflow/builtin/" + key, ids)
        for key in ["fix-until-tests-pass", "review-and-open-pr", "review-local-change"]:
            self.assertIn("composite/builtin/" + key, ids)
        self.assertTrue(all("yaml" not in e for e in examples))
        matches = self.client.call("list_examples", topic="retry-check")["examples"]
        target = "manual/workflows/statecharts/retry-check"
        sources = [e["source"] for e in matches if e["id"] == target]
        self.assertEqual([(s.get("page_id"), s.get("section_id")) for s in sources],
                         [("workflows/statecharts", "failure-and-bounded-retries")],
                         f"Expected exactly one {target} in {matches}")
        self.assertFalse(self.client.call("list_examples", topic="absentxyz")["examples"])

    def test_get_example(self):
        for name in ["retry-check", "reviews", "plan_review"]:
            target = "manual/workflows/statecharts/" + name
            example = self.client.call("get_example", id=target)
            self.assertEqual(example["id"], target)
            section = example["source"]
            if name == "retry-check":
                self.assertEqual((section["page_id"], section["section_id"]),
                                 ("workflows/statecharts", "failure-and-bounded-retries"))
            md = self.client.call("read_docs", page_id=section["page_id"], section_id=section["section_id"])["markdown"]
            self.assertIn("```yaml\n" + example["yaml"] + "```", md)
            self.assertTrue(example["operations"])
        feature = self.client.call("get_example", id="workflow/builtin/local-feature")
        self.assertTrue(self.client.call("validate_workflow", yaml=feature["yaml"])["valid"])
        review = self.client.call("get_example", id="composite/builtin/review-local-change")
        self.assertIn("phase", review["inputs"])
        composite = self.client.call("get_example", id="composite/builtin/fix-until-tests-pass")
        self.assertIn("plan", composite["inputs"])
        self.client.rejects("get_example", id="../../.env")

    # Selected explicitly by check-manual-rebuild.py on its edited manuals only.
    def assert_before(self, items, first, second):
        self.assertIn(first, items)
        self.assertIn(second, items)
        self.assertLess(items.index(first), items.index(second), items)

    def fixture_editorial_order(self):
        self.assert_before(self.directory("index"), ("page", "agents"), ("page", "projects"))
        self.assert_before(self.directory("workflows/statecharts"),
                           ("heading", "outline-fixture"), ("heading", "approval-and-waiting-cycles"))

    def fixture_earlier_page(self):
        hits = self.client.call("search_docs", query="How do I retry a failed check?", limit=8)["matches"]
        heading = "retry-step-on-a-failed-run"
        self.assert_before([(hit["page_id"], hit["section_id"]) for hit in hits],
                           ("projects", heading), ("workflows", heading))

    def fixture_repeated_headings(self):
        for section, marker in [("repeat", "First."), ("other-repeat", "Second.")]:
            passage = self.client.call("read_docs", page_id="about/fixture", section_id=section)
            self.assertEqual(passage["context"][-1], "Repeat")
            self.assertEqual(passage["markdown"].partition("\n")[2].strip(), marker, section)

    def fixture_earlier_example(self):
        matches = self.client.call("list_examples", topic="retry-check")["examples"]
        ids = [e["id"] for e in matches]
        greeting = "manual/workflows/statecharts/greeting"
        retry = "manual/workflows/statecharts/retry-check"
        self.assert_before(ids, greeting, retry)
        report = self.client.call("validate_workflow", yaml=self.client.chart("greeting"))
        self.assertTrue(report["valid"], report)

    def test_validate_workflow(self):
        def check(yaml):
            return self.client.call("validate_workflow", yaml=yaml)
        files = self.client.chart("local-files")
        self.assertTrue(check(files)["valid"])
        for bad in ["steps.check.artifacts.plan", "steps.check.artifacts.missing", "inputs.report"]:
            report = check(files.replace("steps.check.artifacts.report", bad))
            self.assertFalse(report["valid"], report)
            self.assertTrue(report["errors"][0]["pointer"].endswith("/inputs/result/from"), report)
        source = self.client.chart("retry-check")
        broken = source.replace("bruk.shell", "bruk.shel")
        for draft in ["[", broken, source.replace("command:", "wrong:"),
                      source.replace("target: passed", "target: absent"),
                      source.replace("launch_error", "run_check"),
                      "id: loop\ninitial: a\nstates: {a: {always: {target: a}}}"]:
            report = check(draft)
            self.assertFalse(report["valid"], draft)
            self.assertGreater(report["errors"][0]["line"], 0)
            self.assertGreater(report["errors"][0]["column"], 0)
        self.assertTrue(check("id: test\ninitial: a\nstates: {a: {type: final}, b: {type: final}}")["warnings"])
        self.client.rejects("validate_workflow", yaml="x" * 65537)
        self.assertTrue(check(broken.replace("bruk.shel", "bruk.shell"))["valid"])

    def test_explain_workflow(self):
        def graph(name):
            return self.client.call("explain_workflow", yaml=self.client.chart(name))
        retry = graph("retry-check")
        self.assertFalse(retry["partial"])
        self.assertTrue({"onDone", "onError", "onTimeout"} <= {t["trigger"] for t in retry["transitions"]})
        self.assertIn("request_changes", json.dumps(graph("revision")))
        reviews = graph("reviews")
        self.assertIn("Parallel", [s["kind"] for s in reviews["states"]])
        self.assertGreaterEqual(len({w["path"] for w in reviews["invocations"]}), 3)
        self.assertTrue(self.client.call("explain_workflow", yaml="[")["partial"])

    def test_evaluate_expression(self):
        def evaluate(source, mode="expression", **scope):
            return self.client.call("evaluate_expression", source=source, mode=mode, **scope)
        self.assertEqual(evaluate("event.choice", event={"choice": "yes"})["value"], "yes")
        self.assertEqual(evaluate("event.choice ?? 4")["value"], 4)
        self.assertFalse(evaluate("exists(event.choice)")["value"])
        self.assertIn("diagnostic", evaluate("event.choice"))
        self.assertIn("diagnostic", evaluate("true + 1"))
        for template, expected in [("{{ steps.test.exit_code }}", 7), ("code {{ steps.test.exit_code }}", "code 7")]:
            self.assertEqual(evaluate(template, "template", steps={"test": {"exit_code": 7}})["value"], expected)
        self.assertEqual(evaluate("{{ inputs.a }}", "template", inputs={"a": "{{ inputs.b }}"})["value"], "{{ inputs.b }}")

    def test_check_intake(self):
        def check(kind, inputs):
            yaml = "id: sample\nmeta: {bruk: {inputs: {" + inputs + "}}}\ninitial: end\nstates: {end: {type: final}}"
            return self.client.call("check_intake", yaml=yaml, kind=kind)["intake"]
        for kind in ["issue", "pull_request"]:
            first = "a: {type: " + kind + "}"
            self.assertEqual(check(kind, first)["fills"], "a")
            self.assertFalse(check(kind, "")["compatible"])
            for other in ["string", kind]:
                self.assertEqual(check(kind, first + ", b: {type: " + other + ", required: true}")["blocking"], "b")
            self.assertTrue(check(kind, first + ", b: {required: true, default: ok}")["compatible"])
        self.client.rejects("check_intake", yaml="x", kind="invalid")

    def test_simulate_workflow(self):
        def done(name, attempt=1, **output):
            return dict(type="completed", invoke_id=name, attempt=attempt, output=output)
        def simulate(name, *outcomes):
            return self.client.call("simulate_workflow", yaml=self.client.chart(name), outcomes=outcomes)
        timer = {"type": "timer"}
        events = [done("run_check", 1, exit_code=1), timer, done("run_check", 2, exit_code=1),
                  timer, done("run_check", 3, exit_code=0)]
        result = simulate("retry-check", *events)
        self.assertEqual(result["status"], "completed")
        self.assertEqual(result, simulate("retry-check", *events))
        self.assertTrue(result["trace"][1]["transitions"])
        self.assertEqual(simulate("retry-check", events[0])["trace"][-1]["timer_ms"], 500)
        failed = dict(type="failed", invoke_id="run_check", attempt=1, error={"message": "offline"})
        self.assertEqual(simulate("retry-check", failed)["status"], "failed")
        review = simulate("revision", done("frontend_review", choice="request_changes", output="fix"),
                          done("revise_ui", output="fixed"))
        self.assertEqual(review["trace"][-1]["pending"][0]["attempt"], 2)
        parallel = simulate("reviews", done("backend_review", output="ok"), done("frontend_review", output="ok"))
        self.assertEqual(len(parallel["trace"][0]["pending"]), 2)
        for event in [events[2], done("unknown")]:
            self.client.rejects("simulate_workflow", yaml=self.client.chart("retry-check"), outcomes=[event])
        source = self.client.chart("retry-check").replace("exit 1", "touch SHOULD_NOT_EXIST")
        self.client.call("simulate_workflow", yaml=source)
        self.assertFalse((self.client.cwd / "SHOULD_NOT_EXIST").exists())
        self.client.rejects("simulate_workflow", yaml=source, outcomes=[timer] * 65)

    def test_list_builtin_agents(self):
        def agents():
            return self.client.call("list_builtin_agents")["agents"]
        first = agents()
        self.assertEqual({a["id"] for a in first}, {"planner", "implementer", "reviewer", "pr-author"})
        self.assertTrue(all(a["origin"] == "builtin" and "instructions" not in a for a in first))
        folder = self.client.cwd / ".agents/bruk/agents"
        folder.mkdir(parents=True)
        (folder / "reviewer.md").write_text("PRIVATE")
        self.assertEqual(agents(), first)

    def test_describe_agent(self):
        for name in ["reviewer", "implementer"]:
            agent = self.client.call("describe_agent", id=name)
            self.assertEqual(agent, self.client.call("describe_agent", id="builtin/" + name))
            source = Path(__file__).resolve().parents[1] / "crates/factory-workflows/builtins/agents" / (name + ".md")
            self.assertIn(agent["instructions"], source.read_text())
        self.client.rejects("describe_agent", id="project/reviewer")

    def test_list_builtin_skills(self):
        skills = self.client.call("list_builtin_skills")["skills"]
        ids = [s["id"] for s in skills]
        self.assertEqual(ids, sorted(set(ids)))
        self.assertTrue({"minimal-diffs", "test-verification"} <= set(ids))
        self.assertTrue(all(s["canonical_id"] == "builtin/" + s["id"] for s in skills))

    def test_validate_agent(self):
        def check(text, **kw):
            result = self.client.call("validate_agent", markdown=text, **kw)
            self.assertNotIn("PRIVATE", json.dumps(result))
            return result
        self.assertEqual(check("PRIVATE", fallback_id="author")["id"], "author")
        for text in ["---\nid: [\n---", "---\nid: ../x\n---", "---\nsandbox: bad\n---", "---\na: x"]:
            self.assertFalse(check(text)["valid"])
        self.assertIn("tools.other", str(check("---\ntools: {other: 1}\n---\nPRIVATE")["warnings"]))
        self.assertTrue(check("---\nextends: project/base\n---")["warnings"])
        self.assertFalse(check("PRIVATE", fallback_id="../a")["valid"])

    def test_validate_theme(self):
        source = Path(__file__).resolve().parents[1] / "examples/native-module/themes/module.json"
        draft = json.loads(source.read_text())
        report = self.client.call("validate_theme", json=source.read_text())
        self.assertTrue(report["valid"])
        self.assertEqual(report["themes"], ["paper", "indigo"])
        self.assertEqual(report["wcag"], "aa")
        self.assertEqual(report["warnings"], [])

        def cli(*args, stdin=None):
            return subprocess.run([binary, "theme", "validate", *args], input=stdin,
                                  cwd=self.client.cwd, env=self.client.env,
                                  timeout=10, capture_output=True, text=True)

        # The packaged binary may have no access to this checkout.
        with tempfile.TemporaryDirectory(dir=self.client.cwd) as directory:
            module = Path(directory) / "module.json"
            module.write_text(source.read_text())
            for path in [module, module.parent]:
                result = cli("--format=json", path)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout), report)
            plain = cli(module)
            self.assertEqual(plain.returncode, 0, plain.stderr)
            self.assertIn("indigo", plain.stdout)
            explicit = cli("--format=text", module)
            self.assertEqual(explicit.returncode, 0, explicit.stderr)
            self.assertEqual(explicit.stdout, plain.stdout)

        selection, = self.client.call("validate_theme", json=source.read_text(), wcag="aaa")["warnings"]
        self.assertEqual(selection["theme"], "indigo")
        self.assertEqual(selection["foreground_color"], "#FFFFFF")
        self.assertEqual(selection["background"], "accent")
        self.assertAlmostEqual(selection["ratio"], 6.744776, places=6)
        paper = draft["manifest"]["contributions"]["themes"][0]
        paper["dark"]["foreground"] = "#949494"
        text = json.dumps(paper)
        self.assertFalse(self.client.call("validate_theme", json=text)["warnings"])
        enhanced = self.client.call("validate_theme", json=text, wcag="aaa")
        self.assertTrue(enhanced["valid"])
        self.assertTrue(enhanced["warnings"])
        for warning in enhanced["warnings"]:
            self.assertEqual(warning["theme"], "paper")
            self.assertEqual(warning["appearance"], "dark")
            self.assertEqual(warning["minimum"], 7)
            self.assertLess(warning["ratio"], 7)
        result = cli("-", "--wcag", "aaa", "--format=json", stdin=text)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), enhanced)

        paper["dark"]["foreground"] = "SENTINEL"
        text = json.dumps(draft)
        invalid = self.client.call("validate_theme", json=text)
        self.assertFalse(invalid["valid"])
        self.assertIn("dark.foreground", str(invalid["errors"]))
        self.assertNotIn("SENTINEL", str(invalid))
        result = cli("-", stdin=text)
        self.assertEqual(result.returncode, 1)
        self.assertIn("#RRGGBB", result.stderr)
        result = cli("--format=json", "-", stdin=text)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(json.loads(result.stdout), invalid)
        for option in ["--json", "--format=xml", "--format="]:
            self.assertEqual(cli(option, "-", stdin=text).returncode, 2)
        self.assertEqual(cli("--wcag", "a", "-").returncode, 2)
        self.assertEqual(cli("--help").returncode, 0)
        self.assertFalse(self.client.call("validate_theme", json=str(source))["valid"])
        self.client.rejects("validate_theme", path=str(source))
        self.client.rejects("validate_theme", json=text, wcag="a")
        self.client.rejects("validate_theme", json=" " * 65537)
        self.assertFalse(any(self.client.cwd.iterdir()))

    def test_validate_mcp_config(self):
        def check(text, **args):
            r = self.client.call("validate_mcp_config", json=text, **args)
            self.assertNotIn("SENTINEL", json.dumps(r))
            return r
        data = {"local": {"command": "SENTINEL", "args": ["SENTINEL"], "env": {"KEY": "${TOKEN:-SENTINEL}"}},
                "remote": {"url": "https://SENTINEL", "headers": {"Authorization": "SENTINEL"}}}
        valid = check(json.dumps({"mcpServers": data}))
        self.assertTrue(valid["valid"])
        self.assertEqual(valid["variable_scope"], "unknown")
        self.assertTrue(valid["servers"][0]["variables"][0]["fallback"])
        data.update({"bruk__x": {"command": "SENTINEL"}, "off": {"url": "SENTINEL", "disabled": True},
                     "broken": {"command": "SENTINEL", "url": "SENTINEL"}})
        mixed = check(json.dumps({"mcpServers": data}), requested_servers=["off", "gone"], available_variables=[])
        self.assertEqual(mixed["missing"], ["gone"])
        self.assertTrue(any(s["reserved"] for s in mixed["servers"]))
        self.assertFalse(mixed["valid"])
        self.assertTrue(mixed["invalid"])
        self.assertEqual(check("{SENTINEL")["line"], 1)

    def test_explain_permissions(self):
        config = json.dumps({"mcpServers": {"docs": {"command": "SENTINEL"}, "off": {"url": "SENTINEL", "disabled": True}}})
        def explain(markdown, **args):
            r = self.client.call("explain_permissions", markdown=markdown, mcp_json=config, **args)
            self.assertNotIn("SENTINEL", str(r))
            return r
        r = explain("---\ntools: {allow: [Read, Edit], deny: [Edit]}\n---", tools=["Read", "Write", "Bash"], sandbox="workspace_write")
        self.assertEqual([t["decision"] for t in r["tools"]], ["conditional", "denied", "denied"])
        r = explain("---\ntools: {allow: [Read, mcp__docs__find]}\n---", step_mcp=["docs", "off", "gone"],
                    servers=["docs", "off", "gone"], tools=["mcp__docs__find", "mcp__docs__edit"])
        self.assertEqual([s["decision"] for s in r["servers"]], ["selected", "excluded", "excluded"])
        self.assertEqual(r["tools"][1]["decision"], "denied")
        r = explain("---\nextends: builtin/reviewer\n---", servers=["docs"], tools=["Edit"])
        self.assertEqual(r["servers"][0]["decision"], "excluded")
        self.assertEqual(r["tools"][0]["decision"], "denied")
        self.assertEqual(explain("", sandbox="read_only", servers=["docs"])["servers"][0]["decision"], "excluded")

    def installation(self, wal=True):
        root = self.client.cwd / "installation"
        home = root / "home"
        home.mkdir(parents=True)
        db = sqlite3.connect(home / "bruk.db")
        self.addCleanup(db.close)
        if wal:
            db.execute('PRAGMA journal_mode=WAL')
        db.executescript("""
            PRAGMA user_version=21;
            CREATE TABLE projects(id INTEGER PRIMARY KEY,name TEXT,root_path TEXT);
            CREATE TABLE project_settings(project_id INTEGER PRIMARY KEY,value_json TEXT);
            CREATE TABLE app_settings(key TEXT PRIMARY KEY,value_json TEXT);
            CREATE TABLE module_state(module_id TEXT PRIMARY KEY,enabled INTEGER);
        """)
        return root, db

    def connect(self, root, *flags):
        client = Client(root, *flags)
        client.initialize()
        self.addCleanup(client.close)
        return client

    def test_app_scope(self):
        for name in ["list_projects", "describe_project", "describe_intakes", "explain_run", "diagnose_project"]:
            self.assertNotIn(name, [t["name"] for t in self.tools])
            self.assertIn("error", self.client.request("tools/call", name=name, arguments={}))
        client = Client(self.client.cwd, "--app-data")
        client.initialize()
        client.rejects("list_workflows")
        client.rejects("diagnose_project")
        client.rejects("list_projects", root="/")
        client.close()

    def test_checkout_scope(self):
        self.assertIn("error", self.client.request("tools/call", name="list_workflows", arguments={}))
        client = Client(self.client.cwd, "--checkout", str(self.client.cwd))
        client.initialize()
        client.rejects("list_projects")
        client.rejects("diagnose_project")
        client.rejects("list_workflows", root="/")
        client.close()

    def test_list_projects(self):
        root, db = self.installation()
        client = self.connect(root, "--app-data")
        self.assertFalse(client.call("list_projects")["projects"])
        db.executemany("INSERT INTO projects VALUES(?,?,?)", [(i, f"A{i}", "/PRIVATE") for i in range(1, 54)])
        db.commit()
        def files():
            return {p.name: p.read_bytes() for p in client.home.iterdir()}
        before = files()
        first = client.call("list_projects")
        self.assertEqual(first, client.call("list_projects"))
        self.assertNotIn("PRIVATE", str(first))
        self.assertEqual(len(client.call("list_projects", after=first["next_after"])["projects"]), 3)
        client.rejects("list_projects", after=-1)
        self.assertEqual(before, files())
        db.execute("UPDATE projects SET name='renamed' WHERE id=1")
        db.commit()
        self.assertEqual(client.call("list_projects")["projects"][0], dict(id=1, name="renamed"))

    def test_describe_project(self):
        root, db = self.installation()
        db.execute("INSERT INTO projects VALUES(1,'A','/PRIVATE')")
        db.commit()
        client = self.connect(root, "--app-data")
        def describe():
            return client.call("describe_project", project_id=1)
        self.assertEqual(describe()["source"], "initial defaults")
        settings = dict(default_provider="codex", sandbox_mode="read_only", use_isolated_worktrees=True,
                        auto_cleanup_worktrees=False, max_concurrent_runs=3, max_parallel_steps=6,
                        step_timeout_minutes=45, env_vars=["PRIVATE"])
        db.execute("INSERT INTO project_settings VALUES(1,?)", [json.dumps(settings)])
        db.execute("INSERT INTO module_state VALUES('bruk.openrouter',0)")
        db.commit()
        result = describe()
        self.assertNotIn("PRIVATE", str(result))
        self.assertEqual(result["parallel_steps"], {"effective": 6, "override": 6})
        self.assertIsNone(result["subagents"]["override"])
        self.assertIn({"id": "bruk.openrouter", "enabled": False}, result["modules"])
        client.rejects("describe_project", project_id=2)
        db.execute("UPDATE project_settings SET value_json='{}'")
        db.commit()
        client.rejects("describe_project", project_id=1)

    def test_export_workflow_json(self):
        root = self.client.cwd
        folder = root / ".agents/bruk/workflows"
        folder.mkdir(parents=True)
        source = """id: fix-issue
description: PRIVATE
initial: build
states:
  build:
    invoke:
      id: check
      src: bruk.shell
      input: {command: PRIVATE}
      onDone: {target: done}
  done: {type: final}
"""
        (folder / "override.yaml").write_text(source)
        (folder / "reviews.yaml").write_text(self.client.chart("reviews"))
        (folder / "invalid.yaml").write_text("id: BAD PRIVATE\nstates: [")
        (root / "outside.yaml").write_text("id: outside\ninitial: end\nstates: {end: {type: final}}")
        (folder / "link.yaml").symlink_to(root / "outside.yaml")
        tool = "export_workflow_json"
        self.client.rejects(tool, id="fix-issue", full=True)
        client = self.connect(root, "--checkout", str(root))
        full = client.call(tool, id="fix-issue", full=True)
        self.assertEqual(full, client.call(tool, id="project/fix-issue", full=True))
        self.assertEqual(full["description"], "PRIVATE")
        self.assertEqual(full["states"]["build"]["invoke"]["input"]["command"], "PRIVATE")
        self.assertNotIn("PRIVATE", str(client.call(tool, id="fix-issue")))
        for ref in ["invalid", "outside", "../outside.yaml", "missing"]:
            client.rejects(tool, id=ref, full=True)
        client.rejects(tool, id="fix-issue", root=str(root))

        # Load actual exports in the two pinned tools. Neither tool gets a
        # provider, credential or expression evaluator.
        for ref, count in [("builtin/fix-issue", 10), ("reviews", 5)]:
            machine = client.call(tool, id=ref)
            graph = json.loads(subprocess.check_output(
                ["node", Path(__file__).with_name("xstate-graph.mjs").resolve(), "-"],
                input=json.dumps(machine).encode(), cwd=root, timeout=10))
            self.assertEqual(len(graph["nodes"]), count)
            if ref == "reviews":
                self.assertEqual(len(graph["edges"]), 5)
                self.assertTrue(all(e["label"].startswith("done_") for e in graph["edges"]))
        self.assertEqual((folder / "override.yaml").read_text(), source)

    def test_list_workflows(self):
        root = self.client.cwd
        folder = root / ".agents/bruk/workflows"
        folder.mkdir(parents=True)
        team = root / "team/workflows"
        team.mkdir(parents=True)
        (folder.parent / "bruk.yaml").write_text("modules: [{name: team, source: {path: team}}, {name: out, source: {path: ../out}}]")
        yaml = "id: fix-issue\ninitial: done\nstates: {done: {type: final}}\n# PRIVATE"
        for path in [folder / "a.yaml", folder / "b.yml", team / "a.yaml"]:
            path.write_text(yaml)
        (folder / "bad.yaml").write_text("PRIVATE: [")
        (folder / "unsafe.yaml").write_text("id: test\nmeta: {bruk: {draft: true, name: /PRIVATE/data}}")
        (folder / "draft.yaml").write_text("id: demo\nmeta: {bruk: {draft: true}}")
        client = self.connect(root, "--checkout", str(root))
        result = client.call("list_workflows")
        self.assertNotIn("PRIVATE", str(result))
        self.assertTrue(result["skipped"])
        rows = result["workflows"]
        self.assertIn("draft", [w["status"] for w in rows])
        self.assertTrue(any(w.get("diagnostic") == "Duplicate definition" for w in rows))
        self.assertIn("team/fix-issue", [w["canonical_id"] for w in rows])
        self.assertEqual([w["origin"] for w in rows if w["effective"] and w["id"] == "fix-issue"], ["project"])
        client.rejects("list_workflows", offset=9999)

    def test_describe_intakes(self):
        root, db = self.installation()
        db.execute("INSERT INTO projects VALUES(1,'A','/PRIVATE')")
        db.commit()
        c = self.connect(root, "--app-data")
        def read():
            return c.call("describe_intakes", project_id=1)["intakes"]
        self.assertFalse(read())
        rules = [dict(name=name, enabled=name != "off", source_id="gh", workflow_name=workflow,
                      kind=kind, filters=[{"value": "PRIVATE"}]) for name, workflow, kind in
                 [("off", None, "issue"), ("first", "fix-issue", "issue"),
                  ("other", None, "issue"), ("reviews", "review-pr", "pull_request")]]
        value = dict(sources=[dict(id="gh", module_source_id="github")], intakes=rules,
                     auto_start_matching_work=True, archived=False)
        db.execute("INSERT INTO project_settings VALUES(1,?)", [json.dumps(value)])
        db.commit()
        result = read()
        self.assertNotIn("PRIVATE", str(result))
        self.assertEqual([i["name"] for i in result], ["off", "first", "other", "reviews"])
        self.assertEqual([i["automatic_start_enabled"] for i in result], [False, True, False, True])
        self.assertEqual(result[3]["source"], "GitHub")
        c.rejects("describe_intakes", project_id=99)

    def test_diagnose_project(self):
        root, db = self.installation()
        folder = root / ".agents/bruk/workflows"
        folder.mkdir(parents=True)
        db.executemany("INSERT INTO projects VALUES(?,?,?)", [(1, "A", str(root)), (2, "B", "/PRIVATE")])
        db.commit()
        c = self.connect(root, "--checkout", str(root), "--app-data")
        def check():
            return c.call("diagnose_project", project_id=1)["findings"]
        self.assertEqual(check(), [])
        c.rejects("diagnose_project", project_id=2)
        rules = [dict(name="PRIVATE", source_id="gh", kind="pull_request", enabled=True,
                      workflow_name=n, filters=[]) for n in ["fix-issue", "missing"]]
        record = dict(sources=[], intakes=rules, archived=False, auto_start_matching_work=True)
        db.execute("INSERT INTO project_settings VALUES(1,?)", [json.dumps(record)])
        db.execute("INSERT INTO module_state VALUES('bruk.openrouter',0)")
        db.commit()
        for i, src in enumerate(["composite/missing", "module/bruk.openrouter/model_call"]):
            (folder / f"{i}.yaml").write_text(f"id: flow{i}\ninitial: a\nstates:\n  a:\n    invoke: {{id: action, src: {src}}}")
        result = check()
        self.assertNotIn("PRIVATE", str(result))
        for cause in ["Missing workflow", "cannot fill", "composite", "disabled module"]:
            self.assertIn(cause, str(result))

    def test_explain_run(self):
        root, db = self.installation()
        db.executescript("""
            INSERT INTO projects VALUES(1,'A','PRIVATE'),(2,'B','PRIVATE');
            CREATE TABLE workflow_runs(id TEXT PRIMARY KEY,project_id INTEGER,status TEXT,hold_json TEXT,view_json TEXT);
            CREATE TABLE workflow_journals(run_id TEXT,project_id INTEGER,terminal INTEGER,state_json TEXT);
            CREATE TABLE run_events(run_id TEXT,project_id INTEGER,seq INTEGER,event_json TEXT);
        """)
        secret = {key: "PRIVATE" for key in ("prompt", "command", "error", "inputs", "outputs",
                                             "diffs", "credentials", "transcript", "checkpoint")}
        c = self.connect(root, "--app-data")

        def read(status):
            db.execute("INSERT OR REPLACE INTO workflow_runs VALUES('run-42',1,?,?,?)",
                       [json.dumps(status), json.dumps(dict(resume=secret)), json.dumps(secret)])
            db.commit()
            result = c.call("explain_run", project_id=1, run_id="run-42")
            self.assertNotIn("PRIVATE", str(result))
            self.assertIn("may have changed", result["snapshot"])
            page, _, section = result["manual"].removeprefix("bruk://manual/").partition("#")
            passage = c.call("read_docs", page_id=page, section_id=section or None)
            if status == "needs_approval":
                self.assertEqual(result["manual"], "bruk://manual/workflows/statecharts#approval-and-waiting-cycles")
                self.assertIn("id: revision", passage["markdown"])
            return result

        c.rejects("explain_run", project_id=1, run_id="missing")
        self.assertIsNone(read("running")["attempt"])
        c.rejects("explain_run", project_id=2, run_id="run-42")
        for seq, attempt in enumerate([1, 2, 2]):
            event = dict(secret, kind="step_started", step_index=3, attempt=attempt)
            db.execute("INSERT INTO run_events VALUES('run-42',1,?,?)", [seq, json.dumps(event)])
        db.execute("INSERT INTO run_events VALUES('run-42',1,4,'incomplete')")
        failure = read("failed")
        self.assertEqual((failure["last_recorded_step_index"], failure["attempt"]), (3, 2))
        self.assertIn("Retry Step", failure["action"])
        self.assertEqual(read("needs_approval")["reason"], "approval")
        self.assertEqual(read("stopped")["reason"], "stopped")
        self.assertEqual(read("succeeded")["reason"], "completed")
        db.execute("INSERT INTO workflow_journals VALUES('run-42',1,0,?)",
                   [json.dumps(dict(phase="Interrupted", issued=[secret], checkpoint=secret))])
        recovery = read("interrupted")
        self.assertTrue(recovery["outcome_uncertain"])
        self.assertIn("Recover Run", recovery["action"])

    def test_locked_store(self):
        root, db = self.installation(wal=False)
        c = self.connect(root, "--app-data")
        before = {p: p.read_bytes() for p in c.home.iterdir()}
        db.execute("BEGIN EXCLUSIVE")
        c.rejects("list_projects")
        db.rollback()
        self.assertEqual(before, {p: p.read_bytes() for p in c.home.iterdir()})
        self.assertEqual(c.call("list_projects")["projects"], [])

    def test_manual_calls_and_access(self):
        root, db = self.installation()
        db.execute("INSERT INTO projects VALUES(1,'Demo',?)", [str(root)])
        db.executescript("""
            CREATE TABLE workflow_runs(id TEXT PRIMARY KEY,project_id INTEGER,status TEXT,hold_json TEXT);
            INSERT INTO workflow_runs VALUES('run-42',1,'"succeeded"',NULL);
            CREATE TABLE workflow_journals(run_id TEXT,project_id INTEGER,terminal INTEGER,state_json TEXT);
            CREATE TABLE run_events(run_id TEXT,project_id INTEGER,seq INTEGER,event_json TEXT);
        """)
        db.close()
        folder = root / ".agents/bruk/workflows"
        folder.mkdir(parents=True)
        (folder / "sample.yaml").write_text("id: flow\ninitial: done\nstates: {done: {type: final}}")
        def snapshot():
            return {p: p.read_bytes() if p.is_file() else None for p in root.rglob("*")}
        before = snapshot()
        app = {"list_projects", "describe_project", "describe_intakes", "explain_run"}
        checkout = {"list_workflows", "export_workflow_json"}
        both = {"diagnose_project"}
        defaults = {t["name"] for t in self.tools}
        self.assertEqual(len(defaults), 19)
        manual = (Path(__file__).resolve().parents[1] / "man/agents/bruk-help.md").read_text()
        allowed = self.connect(root, "--app-data", "--checkout", str(root))
        tools = allowed.request("tools/list")["result"]["tools"]
        self.assertEqual({t["name"] for t in tools}, defaults | app | checkout | both)
        for tool in tools:
            name = tool["name"]
            with self.subTest(name=name):
                self.assertTrue(tool["annotations"]["readOnlyHint"])
                self.assertFalse(tool["annotations"]["destructiveHint"])
                self.assertFalse(tool["annotations"]["openWorldHint"])
                self.assertFalse(tool["inputSchema"]["additionalProperties"])
                example = re.search(r"`" + name + r"`[^`]*`(\{.*?\})`", manual)
                self.assertIsNotNone(example)
                arguments = json.loads(example[1])
                result = allowed.call(name, **arguments)
                self.assertTrue(result.get("valid", True), result)
                allowed.rejects(name, **arguments, database="PRIVATE")
        for flags, included in [(["--app-data"], app), (["--checkout", str(root)], checkout)]:
            client = self.connect(root, *flags)
            visible = client.request("tools/list")["result"]["tools"]
            self.assertEqual({t["name"] for t in visible}, defaults | included)
            for name in (app | checkout | both) - included:
                self.assertIn("error", client.request("tools/call", name=name, arguments={}))
        self.assertEqual(snapshot(), before)

    def test_simulate_module_call(self):
        yaml = self.client.call("get_example", id="manual/modules/step-types/review-summary")["yaml"]
        pending = self.client.call("simulate_workflow", yaml=yaml)
        self.assertEqual(pending["status"], "waiting")
        job, = pending["trace"][-1]["pending"]
        self.assertEqual(job["src"], "module/bruk.openrouter/model_call")
        answer = dict(type="completed", invoke_id=job["invoke_id"], attempt=job["attempt"],
                      output=dict(exit_code=0, output="synthetic"))
        result = self.client.call("simulate_workflow", yaml=yaml, outcomes=[answer])
        self.assertEqual(result["status"], "completed")
        self.assertFalse(any(self.client.cwd.iterdir()))


if __name__ == "__main__":
    binary = str(Path(sys.argv.pop(1)).resolve())
    version = sys.argv.pop(1) if len(sys.argv) > 1 else "0.0.0"
    signal.alarm(90)
    unittest.main()
