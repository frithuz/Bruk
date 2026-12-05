# docs/

This directory holds internal documentation for people working on Bruk itself: how the code is laid
out, what it takes to build, and what it targets. Keep it minimal and focused on what the code
doesn't make obvious: the shape of things and the reasons behind them. Leave out step-by-step
commands and exhaustive lists that go stale; `package.json`, the scripts and the code are the
reference for those.

Documentation for people who use Bruk, and for developers writing modules against its API, is
external-facing and goes in `man/`, not here.

- `architecture.md`: how the workspace is split into crates, and the boundaries between them.
- `building.md`: the tools a build needs, the platforms Bruk targets, build flags, tests and
  releases.
