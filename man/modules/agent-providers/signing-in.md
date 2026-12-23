# Signing in

Check [the host's login policy](../compatibility.md) before checking status,
looking up an account, starting a session or changing a login. In an isolated host, tests
provide fake adapters and their own credentials. In a fresh Bruk Dev session offer only a
separate login. Codex uses a private file store there and Claude leaves out Console, AWS and
Google Cloud. Antigravity requires a shared CLI account, so it explains how to use a named profile.

`AuthStatus::SignedOut` lists the `AuthMethod`s the agent offers. `sign_in` gets the chosen
method, plus what the user typed for an API key (`SignInRequest::secret_input`, a `SecretString`
whose `Debug` output hides it). Pass the key to the agent, or keep it with `ctx.secrets()` when
the agent can't keep it itself. Send what people need to see while it runs through the
`AuthEventSink`: a URL to open, a device code, or a status line. When the `CancelToken` fires or
`SignInRequest::timeout()` passes, give up and stop whatever the sign-in started: kill the login
command, cancel the request. Return `AgentError`s as `ModuleError::Agent` (`?` converts them), so
a timeout reads as one.

The host runs one sign-in per [account](README.md#account-lifecycle) at a time.
If two logins need the same browser callback port, explain how to finish the first or use
a device code. Keep cancellation and progress tied to the original account.

Each sign-in has its own thread and timeout, the one asked for, or `SignInRequest::DEFAULT_TIMEOUT_SECS` (15 minutes, as long as an
OpenAI device code stays valid). It fires the token when people press Cancel on the settings page,
when the timeout passes and when Bruk quits. A module that is still signing in a few seconds later
is left behind, and the call returns `AgentError::Timeout` or `Cancelled` anyway, so an abandoned
browser or device-code login never keeps the agent signing in until Bruk restarts. Meanwhile
`ModuleHost::sign_in_progress` has what the sign-in has shown (the page, the code, the last status
line) and when it gives up, for a settings page opened after it started.

Bruk shows every sign-in URL so people can open it again or copy it, and opens it in the default
browser unless the agent already has: once per sign-in, and only `https` pages or `http` ones on
this Mac (a login's callback page). Send `AuthEvent::open_url` when the agent only prints the URL
(Antigravity), and `AuthEvent::already_opened_url` when its login opens the browser itself (Claude
and Codex), so people don't get a second tab. Everything the sign-in shows, and its error, has the
typed key, and the secrets of every session running at the time, removed.

Say where the login lives on `AuthStatus::SignedIn`, so the settings page can tell people what
signing out does:

- `shared_machine_wide`: the login lives in the user's keychain or home folder and is shared with
  other apps that run the same agent (Antigravity’s CLI keychain login, for example), so signing out here signs them out too.
- `linked_login`: the login is the user's own, linked into the agent's private folder (Codex's
  `auth.json`). Signing out here only removes the link and leaves them signed in.

An agent whose login is always kept machine-wide also sets `AgentCapabilities::machine_wide_login`
(since API 0.3), so Sign Out warns that it signs the other apps out too while the status is
`Unknown`, which has no `shared_machine_wide` to say it.

Bruk goes by the same when people [reset Bruk](../../projects/resetting.md): it calls `sign_out` for
an agent with `supports_sign_out` whose login is none of those, turning its module on for it if it's
off, before it deletes the module's folders. A login your agent keeps anywhere else, such as a
Keychain item of its own, goes only if `sign_out` deletes it.

Say `AuthStatus::SignedIn` only when something proves the login. When nothing can (the agent has
no `auth/status` and keeps its login where others can sign it out), say `AuthStatus::Unknown`
with a reason and the methods: the page shows "Sign-in unknown", offers signing in again, and keeps
Sign Out on offer. A turn that works proves the login, so a module may say signed in after one
until a session or turn finds the login gone (Antigravity's does, from launch or its last sign-in).
A turn the agent ends as if it had worked, but with its own error as the reply, hasn't worked:
Antigravity's and Codex's modules fail it, and it proves nothing.
When a session fails for lack of a login, note it, so the next status says signed out, and make
the `AgentError::AuthRequired` say where to sign in again.

What Bruk does with the status:

- `SignedOut` holds work that needs this account. Chats keep the original account.
  Signing in to another account leaves the hold in place. Other accounts can keep working.
- `Unknown` allows manual use when the agent may still be signed in. Automatic starts wait
  until a status says `SignedIn`, whoever manages the login.
- A login the module knows can't work (a cloud sign-in missing a setting, or the agent reporting
  another login than the one chosen) needs signing in, not `Unknown`: return
  `AuthStatus::needs_sign_in(reason, methods)`, a `SignedOut` whose `reason` (since API 0.3) the
  page shows under "Not signed in", saying what to fix.
- A sign-in the agent reports but can't vouch for, because the provider is only asked when a
  session uses it (Claude through Amazon Bedrock or Google Vertex AI, whose credentials expire or
  lack the model in the region), stays `SignedIn`, with `AgentStatus::sign_in_unverified` (since
  API 0.3) saying what to do when the provider refuses it, as a sentence that names the agent and
  ends without a period (`with_sign_in_unverified`). Such a status doesn't clear a sign-out a
  session or turn found: Bruk keeps it, with that as why, until people try the step or chat again
  (Retry Step, Try Again) or sign in again, or a status without it says signed in. Leave it unset
  when the status proves the login.
- A login the agent signed out of itself that signing in again here can't bring back (Codex's
  linked login, after codex-acp revoked its tokens) is a `needs_sign_in` saying what will, and
  leaves the method that would only link it again out of the methods.

## Removing the agent

When people remove an account in Settings › Providers, or reset Settings, Bruk calls
`forget_secrets` (since API 0.3) on a worker thread for each removed account. Delete the
secrets the module keeps for that account with `ctx.secrets()`, such as an API key it signs in with, so the agent
added again isn't signed in with them, and say what goes in `AgentDescriptor::removal_note`, as
sentences that name the agent: Bruk shows them when it asks people to confirm removing the agent,
and in its message once Settings are reset. Leave what's installed, and a login the agent keeps
itself, alone, and never touch another app's login. An error is shown in Settings. By default
nothing is deleted and there's no note. While the module is turned off, or hasn't loaded yet, Bruk
keeps a note and calls `forget_secrets` as soon as it loads, before it checks the agent.

Codex removes its local link. Antigravity clears the selected method in this profile's
settings. Neither calls the provider's logout. Claude deletes only the API key Bruk keeps.

```rust
fn forget_secrets(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
    ctx.secrets().delete("anthropic-api-key")
}
```

## Sign-in errors

A session that won't open, or a turn that fails, with `AgentError::AuthRequired`, a subagent's as
well as a step's or chat's own, holds its workflow run at that step as needing sign-in (Retry Step
runs the step again once the agent is signed in), or locks its chat as needing sign-in, and Bruk checks the agent again at once, counting it as signed
out until the check answers. This affects only work using the same account.
So return `AuthRequired` only when signing in would help: ACP's authentication error (`-32000`),
which `factory_acp`'s client turns into it, or what the module itself knows means it (a cloud
sign-in missing a setting, say). Don't decide it from what any error or reply happens to say: an
MCP server's error the agent passes on can say "not logged in" or "please sign in" too, and so can
the model's reply, and `factory_acp`'s client never reads them that way. Nor is every `-32000` the
agent's: the MCP TypeScript SDK uses it for a closed connection, so the client takes a `-32000`
that names one of the session's MCP servers (or passes on the SDK's own `MCP error`) as that
server's failure.

`-32000` is only the general sign. Agents send it for things signing in won't fix, and report some
sign-outs another way, so each module corrects it in `AcpAdapter::classify_error`, both ways: with
the fields its agent sends where it sends any (Claude's `data.startupFailureReason` and
`data.errorKind`, Antigravity's `data.reason`), and where it sends none, by matching the agent's
own exact words, only where the agent itself puts them, with a test that names the adapter version
it was checked against. The built-in modules match these:

- Codex's `LOGGED_OUT` sentence, which codex-acp adds to the `data` of the `-32603` it fails a
  session or turn with once it has logged Codex out (`sign_in::codex::classify_error`).
- Antigravity's `NO_METHOD` message on a `-32000` without a `data.reason`, and ACP's bare
  wording for one with no message of the server's own (`sign_in::antigravity::classify_error`).
- Antigravity's `SIGN_IN_PROMPT`, which the server prints on stderr when it starts a Google
  sign-in by itself (`starts_sign_in`): no error carries it, so the module stops the server and
  fails the session or turn with `AuthRequired` itself.
- Antigravity's error for a login lost mid-turn (`reply_reports_lost_login`), which the server
  sends as the turn's last message rather than as an error: the module counts it only as the turn's
  last message, and only when the server logged during the turn that the turn failed, so a reply
  that quotes it is only a reply.

Return an error signing in won't fix as `AgentError::Other` with the agent's own message, so the
step or reply fails saying why.

## Signing in over ACP

`factory_acp::client::AcpConnection` wraps ACP's sign-in methods:

- `agent_info().auth_methods`: the methods `initialize` listed, each with its terminal command when it
  has one (`_meta["terminal-auth"]`, or an ACP `terminal` method). `to_auth_method` turns one into an
  `AuthMethod` for the settings page.
- `auth_status`: `auth/status` when the agent offers it, and otherwise the status it pushes
  (`auth/status_update`, merged with the legacy `_auth/status_update` account kind, plan and email).
  `AcpAuthStatus::to_auth_status` makes the `AuthStatus`.
- `sign_in`: signs in whichever way the method works, within `SignInOptions::timeout` and until the
  token fires, then reads the status again (`auth/status`, or the next push), waiting up to
  `SignInOptions::status_wait` (five seconds unless `with_status_wait` says otherwise) and stopping
  at once when the token fires. A method with a terminal command runs it; any other goes through
  `authenticate`.
- `authenticate`: sends `authenticate` with the method's `_meta` (Codex's API key goes in
  `_meta["api-key"]`). URL elicitations the agent sends meanwhile reach the `AuthEventSink` as a device
  code or a URL and are accepted. So do the URLs the agent prints on stderr (Antigravity's Google
  login), each once, as the adapter's `sign_in_output_events` has them: by default for Bruk to open.
  Cancel and the timeout send `$/cancel_request`, which stops Codex's browser login and frees its fixed
  port.
- `run_terminal_auth`: runs a method's terminal command with the agent's own spec
  (`TerminalAuthCommand::spec`), reporting the URLs it prints, and stops it on Cancel or the timeout.
  Claude's command opens the browser itself, so pass `UrlOpening::AlreadyOpened`.
- `logout`.

Ask for the client capabilities the agent needs in `ClientOptions`: `with_terminal_auth` (Claude lists
no methods without it) and `with_elicitation_url` (Codex's device code).

`factory_acp::sign_in` has what differs between the three agents, for their modules to call:

| | Claude (`sign_in::claude`) | Codex (`sign_in::codex`) | Antigravity (`sign_in::antigravity`) |
|---|---|---|---|
| `methods` offers | subscription and Console logins with a terminal command, then Bruk's own (`own_methods`) for an Anthropic API key, Amazon Bedrock and Google Vertex AI | the user's own login when there's one to link (`USER_LOGIN`), then the device code, the browser and an API key | Google login, Gemini Enterprise and Agent Platform |
| Signing in | `sign_in_options`: the command's URLs are only shown; Bruk's own methods start the adapter with the key or the cloud settings instead | `prepare_private_sign_in` first, `sign_in_status` while the browser login waits, `sign_in_options` (the key in `_meta`); the adapter's `sign_in_output_events` come from here | the client's default: the URL on stderr is opened by Bruk |
| `classify_error` | a session refused for its organization (`org_pin_mismatch`, `org_config_refused`) isn't a sign-in; cloud credentials that fail (`cloud_credential_error`) are | a sign-in that didn't complete (`-32000` from `authenticate`) is a failed sign-in, and port 1455 taken says so; a session codex-acp logged out of (`LOGGED_OUT`) is a sign-out | only `logged_out`, `onboarding_failed` and no method chosen (`NO_METHOD`) are sign-outs. A session's server gets `NO_BROWSER`, and `starts_sign_in` finds the sign-in it starts by itself. `reply_reports_lost_login` reads a login lost mid-turn in the server's error, which only the module tells from the reply: the turn's last message, when the server logged during the turn that it failed |
| `auth_status` | Managed subscription or API key, shared Console, Bedrock or Vertex login | `linked_login` for a linked login | `shared_machine_wide`; the server has no `auth/status`, so its module says signed out when its `settings.json` names no method (`auth.type`, which both the server and the module write after signing in), signed in when it names one and a turn has worked since launch or the last sign-in, and unknown before that, and forgets the method when a session finds the login gone (`-32000`) |
| Signing out | `logout` | `sign_out`: the user's own login is only removed from the private home, never `logout` (it revokes the user's tokens with OpenAI), even after a token refresh replaced the link with a file; Bruk's own gets `logout` | `logout` |

Where the CLI offers Google login, Antigravity adds **Use Antigravity CLI login**. It sets
`auth.type` in this profile's settings without sending `authenticate`. Return `Unknown` until
the CLI or a successful turn confirms the account.

In a persistent interactive profile, Codex links the user's `auth.json` into its private
`CODEX_HOME` with `link_user_login` before it
starts, never copying it, and records that the login came from there. `user_auth_files` says where
to look, `auth.json` in the `CODEX_HOME` of Bruk's environment and then in `~/.codex`, and
`find_user_auth_file` picks the first that's there. Exclude every Bruk profile's private Codex
home, including an inherited path from a parent agent and aliases to those folders. The
private config keeps a linked login in the file store (`cli_auth_credentials_store = "file"`):
Codex 0.172 saves refreshed tokens by renaming a new file over the one the link points to, so the
link survives, while the keyring store would delete it. A login the user's Codex keeps in the
keyring isn't used: it's stored under the name of their own `CODEX_HOME`, which the private home
can't see. A file that takes the link's place, as when an older Codex saves refreshed tokens by
renaming a new file over the link itself, is still the user's (`PrivateLogin::ReplacedLink`).
Give `sign_out` the user's file too, so a file holding their tokens that Bruk has no record of
linking counts as theirs (`holds_user_login`). After signing out of the link, it isn't linked again
until people choose **Use your Codex login** (`use_user_login`). Start a new connection after
linking or unlinking: Codex reads the login when it starts.
