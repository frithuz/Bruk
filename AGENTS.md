## Resource usage

Keep the machine responsive during development. Run Cargo commands
sequentially, including across worktrees, and set `CARGO_BUILD_JOBS=2`
for all Rust builds and tests. Prefer targeted checks and tests over
full workspace builds when sufficient. Avoid overlapping CPU-intensive
tasks unless explicitly requested.
