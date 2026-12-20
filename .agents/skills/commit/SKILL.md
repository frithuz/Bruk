---
name: commit
description: >-
  Create a local Git commit or draft a commit message using Bruk's release
  trailers. Use when the user asks to commit changes, prepare staged work
  for commit, or write a commit message.
---

# Commit changes

## Select the changes

Inspect `git status --short`, `git diff --cached`, `git diff`, and relevant
untracked files. For a draft, use the requested diff and leave the index
and history untouched.

For a commit, stage only the intended paths or hunks. Preserve unrelated
staged and unstaged work. If other work is staged, use
`git commit --only -- <paths>` only when the full working copies of those
paths belong in the commit. For mixed hunks, use a temporary index to
isolate the intended changes.

Review the exact diff for accidental files and secrets. Check the intended
index with `git diff --cached --stat` and `git diff --cached --check`.
Run checks relevant to the change.

## Write the message

### Subject

Use `<area>: <imperative summary>` with a short, stable component name.
Add a second prefix only when it clarifies the scope, as in
`settings: fonts: keep custom choices on one row`. Use lowercase except
for proper nouns and acronyms. Omit the trailing period. Aim for 50
characters. **Never exceed 60 characters**, including prefixes and spaces.

### Body

Leave a blank line after the subject. Describe the current behavior in
the present tense, explain why it matters, and state the solution in the
imperative. Wrap body lines at 60 characters. A trivial internal change
can use the subject alone.

### Release trailers

Choose trailers automatically. If the change affects how people use Bruk
or its features, include one `Version-Bump:` and at least one `Changelog:`.
Omit both for internal-only changes. Use any values the user supplied
and fill in missing ones. Choose the highest applicable bump.

- **Major** for breaking changes or required migrations.
- **Minor** for backward-compatible features, settings, or deprecations.
- **Patch** for compatible fixes, UX polish, and small improvements.

**Only `Version-Bump: Major` requires explicit user approval.** If the user
hasn't already approved a Major bump for this commit, explain what breaks,
show the proposed trailers, and wait for approval before committing.
Proceed without confirmation for Minor, Patch, or no release trailers.

After a blank line, group all trailers in the final paragraph. Match the
key and value casing exactly. Write each `Changelog:` entry on one unwrapped
line for end users. Use separate entries for distinct changes. For Major,
include what breaks and how to migrate. Put any issue references in the
same block using `Fixes: #123`, `Ref: #123`, `Updates: #123`.

All trailers should be one entry per value. If multiple issues are references,
there should be multiple `Ref` trailers instead of one with comma separated values.

```text
workflows: skip pending steps on cancellation

Pending steps make cancelled runs look active. Mark
unstarted steps as skipped when a run is cancelled.

Version-Bump: Patch
Changelog: Show unstarted steps as skipped in cancelled workflow runs
```

```text
projects: register projects from the sidebar

The registration form hides the project list, making it
hard to check which projects are already registered.
Open the form inline so the list stays visible.

Version-Bump: Minor
Changelog: Add projects directly from the sidebar
```

```text
tests: remove an unused workflow fixture
```

### Reverts

Keep a native Git revert separate from other changes. Preserve Git's
full `This reverts commit <hash>.` line. Keep the generated `Revert "..."`
subject if it fits within 60 characters. Otherwise shorten it to
`<area>: revert <summary>`. Check stable release history. Omit both release
trailers when cancelling an unreleased change. Flag any original trailers
that Bruk still counts toward the next release. Classify reversions of
shipped changes by their impact on users.

## Verify the result

Check that the entire subject and each body line fit within 60 characters.
Leave trailer lines and Git's exact revert reference unwrapped. For a
draft, return the message and stop.

Commit with hooks enabled. If a hook fails, resolve the issue within
scope and review any changed files before retrying. Verify with
`bash scripts/lint-commit-trailers.sh HEAD`, `git show --stat HEAD`, and
`git status --short`. Report the short hash, subject, release trailers
(if any), checks, and remaining changes. Amend, rewrite history, or push
only when explicitly requested.
