## Resource usage

Keep the machine responsive during development. Run Cargo commands
sequentially, including across worktrees. Each can use up to three
threads, as GitHub Actions runners provide: set `CARGO_BUILD_JOBS=3` for
all Rust builds and tests, and `NEXTEST_TEST_THREADS=3` for test runs.
Prefer targeted checks and tests over full workspace builds when
sufficient. Avoid overlapping CPU-intensive tasks unless explicitly
requested.

## Perfetto

When using the Perfetto skill, skip its downloader setup. Run
`pnpm exec trace_processor` or put the project's `node_modules/.bin` first
on `PATH` for scripts. pnpm installs the matching native binary.
