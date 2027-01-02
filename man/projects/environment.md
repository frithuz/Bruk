# A project's environment

Project Settings › Environment holds what a project's commands run with: the variables you add,
its environment secrets (see [Secrets and credentials](secrets.md)), and where their `PATH` comes
from.

## What commands get

- **Shell steps** run their command with `/bin/sh -c` in the run's working directory without a
  sandbox, whatever the project's sandbox mode. They get Bruk's own environment with the `PATH`
  below, and the project's variables and "Agent and steps" secrets over it, without Bruk's own
  credentials or the secrets the project leaves out. In the step inspector,
  **Technical details** shows **None** for the sandbox. **Config** says which `PATH` the step had.
- **Agents**, in workflow steps and chats, and the commands they run, get the project's variables,
  its "Agent and steps" secrets and the `PATH` below, and of Bruk's own environment only `HOME`,
  `LANG` and `TMPDIR` (see [What an agent sees](../agents/README.md#what-an-agent-sees)). So do
  the programs a module step starts for the run.

An agent can refuse a variable or secret that would change its login, such as
`ANTHROPIC_API_KEY` for Claude or `OPENAI_API_KEY` for Codex. Check the name in the
message and remove that override from the agent's environment. Use **Settings › Providers**
to sign in with the [selected account](../agents/accounts.md#repair-automatic-starts).

## Git and GitHub in shell steps

Shell steps use the SSH agent socket (`SSH_AUTH_SOCK`) from **Settings › Advanced › SSH Agent**.
Choose an SSH agent preset or type a socket path, then click **Apply**. Leave the field empty
to use the detected socket. A project variable overrides that setting, and a
step's `env:` overrides both. For an SSH remote, make sure the agent has a key that can push.

Bruk removes its own `GH_TOKEN` before starting a shell command. Use your GitHub CLI sign-in
or add a [project environment secret](secrets.md#github-cli-in-shell-steps) for `gh`.
The built-in [pull request command](../workflows/README.md#open-a-pull-request) needs both
`git` and `gh` on the shell step's `PATH`.

## PATH

Opened from the Finder, Bruk gets macOS's minimal `PATH`, `/usr/bin:/bin:/usr/sbin:/sbin`, which
misses where Homebrew, rustup, pnpm, nvm and the like put their tools. **Inherit host PATH and
toolchain shims**, on by default, gives shell steps and agents your login shell's `PATH` instead.

- Bruk asks your login shell (`$SHELL -l -i -c`) once, and keeps its answer until it quits. Your
  shell's startup files see `BRUK_RESOLVING_ENVIRONMENT=1`, so they can skip slow or interactive
  setup. A run reads the `PATH` as it starts, and a chat as each reply starts: the first can wait
  up to 10 seconds for your shell.
- A `PATH` you add as a project variable wins over the login shell's, and one in a shell step's
  `env:` wins over both.
- Turned off, commands get Bruk's own `PATH`.
- When your shell can't be asked, or doesn't answer within 10 seconds, commands get Bruk's own
  `PATH`, and each step, or the chat's reply, says why.
- A shell step whose command isn't found (exit 127) says which `PATH` it looked on.
  With inheriting turned off, it also says where to turn it on.
