# Testing

## Check a standalone program

Run these commands in a Bruk checkout after `pnpm install`, which supplies Node.js and
the checker dependencies. The checks work offline. The first command only checks the published schemas and
examples. The others **execute the program** several times. Use trusted builds and fake data.
A fresh temporary home directory keeps normal profile writes separate, but the executable
still has your file and network privileges.

```sh
pnpm lint:protocol
pnpm module:check protocol/1.0/examples/acme.notes
pnpm module:check protocol/1.0/examples/acme.probe --scenario protocol/1.0/examples/acme.probe/scenario.json
```

The [Notes](../../protocol/1.0/examples/acme.notes/bin/notes) and
[Probe](../../protocol/1.0/examples/acme.probe/bin/probe) programs also
[run on their own](standalone.md#use-another-language) with Node.js. You can test a module
written in any language. Supply the directory containing your `module.json`. To check
a development build before copying it to the declared entrypoint, add
`--executable /path/to/program`. A pass covers the [protocol](protocol.md) checks, including
whether the live manifest and registrations agree with the package. Check the directory name,
resources and permissions separately when you assemble the package.

A failure names the contract or method to check. For example, try
`pnpm module:check protocol/1.0/examples/acme.notes --executable protocol/1.0/examples/broken.mjs`
to see what happens when a program prints a banner on stdout. Keep diagnostics on stderr.
The checker discards stderr and omits reply contents from its reports.

Run `pnpm test:module-conformance` to compare the standalone Notes and Probe reports
with their Rust SDK counterparts, check the packaged Greeting example and exercise
failure handling. To include the [SDK tests](crate.md#standalone-executable) in the same
offline build, run `pnpm test:native-modules`.

For a [secret provider](secret-providers.md), run the [standalone vault example](../../examples/native-module/vault/README.md).
Its [scenario](../../examples/native-module/vault/scenario.json) demonstrates a
read-only store, a writable store and a receipt check by operation ID.

### Exercise your contributions

Copy the [Probe scenario](../../protocol/1.0/examples/acme.probe/scenario.json) and replace the
steps with requests for your own contributions. The checker runs them after registration
without opening Bruk. It doesn't invoke arbitrary commands or workflow steps just because you
declare them.

- List any features the scenario needs in `features`. Each step supplies a `method` and
  `params` as in the [request examples](../../protocol/1.0/examples/requests.ndjson).
  The checker supplies the envelope and request IDs.
- Expect an exact JSON `result` or an integer `error` code. Use `callbacks` for requests your
  module sends while the step runs. List them in order, including their parameters and a fake
  result or error object. The checker answers Probe's HTTP requests without contacting a server.
- To test Stop, give the last callback `"cancel": true` and expect `"error": -32800` for
  the step. The checker cancels the step while that callback is waiting. Your module must
  propagate cancellation without waiting for the service to finish.

## Test a Rust module with fake services

`factory_module_api::testing::TestHost` gives a module real host services backed by fakes, so a
module crate's tests need neither the app nor the network:

```rust
use factory_module_api::{services::ProcessOutput, testing::TestHost};

#[test]
fn reports_the_installed_version() {
    let dir = tempfile::tempdir().unwrap();
    let module = AcmeModule::new();
    // Grants exactly the capabilities in the manifest, as Bruk does.
    let host = TestHost::for_module(&module, dir.path());
    // Acme's agent reads its version from `acme-agent --version`.
    host.process().stub("acme-agent", ["--version"], ProcessOutput::ok("0.40.0\n"));

    let agent = host.load(&module).unwrap().remove(0);
    let status = agent.status(&host.context()).unwrap();

    assert_eq!(status.install.usable_version(), Some("0.40.0"));
}
```

`TestHost::load` loads the module as Bruk does (manifest, API version, `init`, and the providers,
settings handler, definitions, issue sources, step types, command handler and view provider against
the manifest, each step type's form against its descriptor). `TestHost::new` grants every
capability; `for_module` and `with_capabilities` grant only those listed. The fakes behind
`host.context()`:

| Fake | What it does |
|---|---|
| `host.process()` | Answers stubbed programs, records every `ProcessSpec` (check arguments, `env_mode` and removed variables), shows the environment a child would get (`resolve_env`), and really runs programs you allow (`allow_passthrough`), such as a fake ACP agent. Anything else fails as not found. |
| `host.http()` | Answers from fixtures per URL (`respond`, or `respond_to` for one method), or once each in turn (`respond_once`, for a call that's tried again, such as a 429 then a 200), simulates checksum failures (`fail_checksum`), and downloads into the module's real temporary folders with progress. |
| `host.storage()` | Real folders under the temporary directory, laid out like Bruk's. |
| `host.settings()` | Settings in memory. |
| `host.secrets()` | Secrets in memory, with the label each was kept with (`value`, `label`, `insert`), and the secrets people picked from Bruk's, by reference (`insert_picked`, `remove_picked`). |
| `host.environment()` | Session environments you set up (`add_session` returns the token). |
| `host.log()`, `host.notifications()` | Remember what was logged, posted and cleared. |
| `host.workspace()` | What Bruk's window shows, as the test sets it: a selected project (`set_project`), an open run (`set_run`, selecting its current step), the selected step (`select_step`), a step's output (`set_step_output`) and the run's changes (`set_diff`). |
| `host.ui_refresh()` | Remembers the views the module asked to draw again (`refreshed`, `take`), refusing views its manifest doesn't list. |

For sessions, pass a `RecordingSessionCallbacks`: it keeps every event (`message_text()` joins the
reply) and answers permission requests with `allowing_once()` (as Bruk does in full access, which
still refuses a `SwitchMode`), the default refusal, or a policy of your own (`with_policy`).
`RecordingAuthEvents` and `RecordingProgress` do the same for sign-in and installs.

To wait for something a module does on a thread of its own, wait on what records it rather than
sleeping or polling: `wait_for_event` on `RecordingSessionCallbacks` and `RecordingAuthEvents`,
`wait_for_report` on `RecordingProgress`, `wait_for` (a line containing some text) on
`host.log()`, `wait_for_requests` on `host.http()`, and `wait_until` on the callbacks and the log
for any other condition. Each wakes as soon as it holds, and gives up after its timeout.

For an issue source, `host.issue_sources(&module)` gives its providers, checked as `load` checks
them. For a step type, `host.step_handlers(&module)` gives its handlers, checked as `load` checks
them. Neither calls `init`, nor do `command_handler` and `view_provider` below.
Make the step's environment with `host.environment().add_session(...)`, which returns its token,
and pass a `RecordingStepLog` to keep what the step logs:

```rust
let post = host.step_handlers(&module).unwrap().remove(0);
let token = host.environment().add_session(&[], &[("CHAT_TOKEN", "xoxb-0123456789")]);
host.process().stub("chat", ["post", "--channel", "#builds"], ProcessOutput::ok("m-42\n"));
let request = StepExecRequest::new("notify", token)
    .with_inputs([
        ("channel".to_owned(), json!("#builds")),
        ("message".to_owned(), json!("Plan ready")),
    ].into_iter().collect());
let log = RecordingStepLog::new();

let outcome = post.execute(&host.context(), request, &log, &CancelToken::new()).unwrap();

assert_eq!(outcome.outputs["message_id"], "m-42");
assert_eq!(log.messages(), ["Posting to #builds"]);
```

To check a step's inputs as Bruk would before running it, use
`descriptor.prepare_inputs(&schema, &inputs)`.

For a [verifier](verification.md), supply a fixed `OperationId` through
`StepExecRequest::with_operation_id`. Simulate a lost acknowledgement by saving the provider
receipt and dropping the response. Look up that ID twice and assert that both lookups yield
the same complete result and that the post count remains one. Test a different ID, missing
evidence, a canceled lookup and a stale account. None can authorize automatic repetition.

For commands, `host.command_handler(&module)` gives the handler, checked as `load` checks it. Build
the request with the context the window would show, and check a `when` with `When::matches`:

```rust
let handler = host.command_handler(&module).unwrap().unwrap();
let context = CommandContext::new(View::WorkQueue)
    .with_projects(true)
    .with_project(ProjectRef::new(7, "api"));
let request = CommandRequest::new(CommandId::from_static("rollback"), CommandSource::Palette, context);

let outcome = handler.run_command(&host.context(), request, &CancelToken::new()).unwrap();

assert_eq!(outcome.message.as_deref(), Some("Rolled api back."));
```

For views, `host.view_provider(&module)` gives the provider, checked as `load` checks it.
`host.render_view` asks for a view as Bruk does and checks the document it returns, and
`host.view_action` uses a control of the document the test saw, checking the action first, and
gives what Bruk would show next (the module's document, or the view asked for again):

```rust
let provider = host.view_provider(&module).unwrap().unwrap();
host.workspace().set_run(Some(RunSnapshot::new("api", "Release prep", 42, RunState::Running)));
let context = CommandContext::new(View::WorkflowRun);
let shown = host.render_view(provider.as_ref(), ViewId::from_static("coverage"), context.clone()).unwrap();

let toggle = ViewAction::new(ViewId::from_static("coverage"), "watch", ViewActionValue::Toggle { on: true }, context);
let next = host.view_action(provider.as_ref(), &shown, toggle).unwrap().document.unwrap();

assert!(matches!(next.control("watch"), Some(Control::Toggle(toggle)) if toggle.on));
```

A view for a sidebar section, a run tab or an inspector panel is tested the same way, with the
context Bruk would give it: the selected project (`with_project`), and the selected step
(`with_step(SelectedStep::new("plan", "Plan").with_kind(StepKind::AgentTask).with_number(1))`).
`TestHost::load` checks the places the manifest lists as Bruk does: each shows a view the module
lists, once.

For an agent that speaks ACP, `factory_acp::testing::FakeAcpAgent` is a process service whose every
process is a fake agent speaking ACP v1 over in-memory pipes. Each turn runs a closure the test
writes, which streams updates, asks for permission, switches modes by itself, waits for Stop or
steering and ends with usage; sign-in can succeed at once, wait for `$/cancel_request`, go through a
URL elicitation, print its URL on stderr (`AuthBehavior::prints_url`, signing in once the test has
seen the URL and calls `release_auth`, or `prints_url_and_waits` for an abandoned browser), fail
with an error, or run a fake terminal command (`TerminalLogin::waiting`
for one that never finishes), and its `auth/status` can depend on the variables the process starts
with (`with_status_for_env`, as Claude reports a key in its environment). Opening a session can
report an MCP server connected (`with_ready_mcp_server`) or failed (`with_mcp_notice`), fail over
one (`failing_mcp_server`), or never answer while one hangs (`with_hanging_mcp_server`). With
`starting_mcp_servers`, it starts the stdio MCP servers a session is given, from ACP `mcpServers` or from `mcp_servers` in a `CODEX_CONFIG` it was started with, as real
processes, and a turn lists and calls their tools (`turn.mcp_server("bruk")`, then `tools()`,
`call`, or `start_call` and `cancel`); closing the session closes their stdin, unless
`leaving_mcp_servers_running` says otherwise. Agents from one `FakeAcpAgent` share who is signed in
and the sessions they kept, so a session can be loaded or resumed in a new process:

```rust
use factory_acp::testing::{FakeAcpAgent, FakeTurnEnd};

let agent = FakeAcpAgent::new().on_prompt(|turn| {
    turn.message("Working");
    if turn.wait_for_cancel(Duration::from_secs(10)) {
        FakeTurnEnd::cancelled()
    } else {
        FakeTurnEnd::end_turn()
    }
});
// agent.services(...) puts it behind your other test services; agent.context() uses it alone.
let connection = AcpConnection::spawn(&agent.context(), spec, options, Arc::new(StandardAdapter), &cancel)?;
// ... then check what the client sent:
assert_eq!(agent.received("session/cancel").len(), 1);
```

What the agent prints on stderr is read apart from the protocol, so wait for the client to log it
(`agent.wait_for_log("stderr: listening", timeout)`, or `turn.log()` inside a turn) before relying on
it.
