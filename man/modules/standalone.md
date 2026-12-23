# Build a standalone module

Build **Greeting** to add a **Name** field to Settings and a **Show greeting** command to the
palette. This example runs as a separate program. Bruk draws the controls and stores each
profile's preferences. No account, network service or project is needed.

## Build and check the package

Start in a Bruk checkout after running `pnpm install`. Choose a fresh output directory.
The packaging command builds Greeting in the example's own Cargo workspace using its
locked dependencies.

```sh
out="$(mktemp -d)"
pnpm module:package "$out"
pnpm module:check "$out/acme.greeting" --scenario examples/native-module/greeting/scenario.json
```

The command prints the folder and ZIP paths and refuses to replace either. To package
another example, add `--example relay`, `--example archive`, `--example themes` or
`--example vault`.

The [Greeting scenario](../../examples/native-module/greeting/scenario.json) calls
**Show greeting** twice. It answers the settings request with an empty map and
then with a saved name. Look for
`PASS contribution scenario`. See [Testing](testing.md#check-a-standalone-program) to run
your own checks.

The folder is named for the module ID. The ZIP has these same three files at its root.

| File | Purpose |
| --- | --- |
| [module.json](../../examples/native-module/greeting/module.json) | The static declaration Bruk reads before approval |
| `bin/greeting` | The compiled program, with execute permission for this Mac |
| [resources/greeting.txt](../../examples/native-module/greeting/resources/greeting.txt) | The template the command reads relative to the program |

## Try it in a fresh profile

1. Open [Bruk Dev](../about/bruk-dev.md) normally to start a fresh session. To keep a test
   profile across launches, give it a new name with `--dev-profile "Greeting Test"`.
2. Under **Settings › Modules**, choose **Install Module…**. Select `acme.greeting.zip` or
   `acme.greeting/module.json` from the output directory. In a macOS file dialog, press ⇧⌘G and
   paste the directory path.
3. Review **Greeting**, ID `acme.greeting`, its command, pane and **Keep settings** access.
   Choose **Approve All & Turn On** if you trust the executable. It runs with your own
   operating system privileges. See [Managing modules](managing.md) before installing an update.
4. In **Greeting**, replace **World** in **Name** with **Ada** and save the field. Close Settings.
   Press ⌘K, choose **Show greeting** and look for **Hello, Ada!** in the status line.

## Adapt the Rust example

Read [greeting.rs](../../examples/native-module/examples/greeting.rs) beside the
[Cargo manifest](../../examples/native-module/Cargo.toml). To start a separate project outside
the checkout, create a binary crate next to it and follow [The crate](crate.md) to depend on
the [Rust SDK](../../crates/factory-module-sdk). Copy the example into `src/main.rs` and build
the binary with `cargo build`. Give it your own module ID and update both declarations.

- `manifest()` declares the command ID `greet`, a settings pane and the settings capability.
  The version comes from Cargo. Keep it in sync with `manifest.version` in `module.json`.
- `settings_handler()` supplies the [pane](settings-panes.md) with a text field keyed by
  `name`. `command_handler()` supplies the [command](commands.md). It calls
  `ctx.settings().load(SettingsScope::Global)` and substitutes the saved name in the template.
  The command also handles the empty map it gets before the first save.
- `factory_module_sdk::run(Greeting)` handles stdin, stdout and callbacks. Keep diagnostics on
  stderr. Use the [package](../../protocol/1.0/package.schema.json) and
  [manifest](../../protocol/1.0/manifest.schema.json) schemas to check the declaration. Copy
  your binary to the relative `entrypoint` in your package and include its resources.

## Use another language

The [JavaScript Notes example](../../protocol/1.0/examples/acme.notes/bin/notes) implements
a settings pane directly over stdin and stdout. [Probe](../../protocol/1.0/examples/acme.probe/bin/probe)
shows how a command can ask the host for HTTP and handle cancellation while waiting.

Both programs use only Node.js built-ins. You can copy either whole package folder
outside the checkout and run its executable directly with Node.js 22 or later on
`PATH`. Keep `module.json` beside the `bin` folder and preserve the executable bit.
There is no build or dependency install for either package.

To try a short exchange in a prepared Bruk checkout, use `pnpm exec` to supply Node.js.
Each input line is a separate request.

```sh
p=protocol/1.0/examples
{
  cat "$p/hello.json" "$p/init.json"
  printf '%s\n' '{"jsonrpc":"2.0","id":3,"method":"module.shutdown","params":{}}'
} | pnpm exec "$p/acme.notes/bin/notes"
```

Expect a live declaration with ID 1, `{"settings_pane":true}` as the result for ID 2 and
`null` for ID 3. Flush each reply. See the [frame schema](../../protocol/1.0/rpc.schema.json)
and [protocol](protocol.md) for request names, callbacks and cancellation.

## If the module stays unavailable

- **Incompatible version** — Compare the [host offer](../../protocol/1.0/examples/hello.json)
  with the declaration. Protocol majors must agree. The API major must match and the module's
  API minor must fit the host. Check required features too. Changing the package version alone
  cannot fix a mismatch. See [Compatibility](compatibility.md).
- **Manifest or registration disagreement** — Run the checker on the installed build in a
  test profile. Compare the live `module.hello` result with the package, including access and
  version. Check that `module.init` registers each declared handler. Rebuild the ZIP after
  changing code or resources and replace the installed package.
- **Crash** — Check the entrypoint, executable permission and resource paths. Fix the package
  and use **Rescan** after manual replacement. If automatic restarts stop, use **Restart Module**.
  For a run interrupted during a write, choose **Recover Run**. A restart cannot prove whether
  the write succeeded. [Verify the outcome](verification.md) before choosing **Confirm Retry**,
  which can repeat an external effect.
