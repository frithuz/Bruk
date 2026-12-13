# Worktrees and changes

A chat that works in a **New worktree** gets one in `chats/<chat-id>/worktree` with its first
message, on a new branch from `HEAD` (see [Chats](README.md)). The project needs a commit first:
a repository without one can't have worktrees, and the message fails saying so.

## The Changes drawer

For git projects, the **Changes** drawer in the chat header shows a live diff of every modified,
staged, and newly created file, plus the commits the chat's branch has ahead of the project's
default branch (**Uncommitted** and **Branch** switch between the two diffs when there are both),
updated automatically after each reply, with per-file folding and a **Collapse all / Expand all**
toggle. Its button in the header shows how many files and lines changed, or how many commits are
ahead. **Commit** asks the agent to commit your edits. **Terminal** and **Finder** open the
chat's working directory. **Commit** and **Apply to Checkout** wait while the agent replies.

**Apply to Checkout** copies a worktree's uncommitted edits into the checkout, or brings its
commits onto the checkout's current branch (fast-forward, or cherry-pick when the checkout has
moved on), which needs a checkout with no uncommitted changes of its own; a worktree with both
commits and uncommitted edits asks you to commit first.

## Opening a pull request

Commit your changes, open **Terminal** from **Changes**, and run `git push -u origin HEAD` to
publish the chat branch. Open a pull request on GitHub from that branch into the project's
default branch, or run `gh pr create` and follow the prompts.

You can also ask the agent to push the branch and open a pull request. It needs a signed-in
`gh` in its environment and a sandbox that allows network access. Choosing a token for
[worktree cleanup](../projects/secrets.md#github-in-chats) or for the
[GitHub source](../projects/issues.md#github) doesn't give it to the chat agent.

## Pruning merged worktrees

**Prune Merged Worktrees**, the branch button beside **New chat** at the top of a git project's
chat list, removes the worktree of every chat whose branch has merged into the project's default
branch, deletes that branch, and archives those chats. A branch counts as merged
when its commits are in the default branch's history (merge commit or fast-forward), were rebased
onto it, or were squashed into one commit on it (checked against the local branch and
`origin/<default branch>`, fetched first), or when `gh` reports a merged pull request from it at
its current commit. The branch is deleted locally, and on its remote (its upstream, or `origin`)
when the remote branch is at the same commit as the local one; a remote branch with other commits
is kept. Worktrees with uncommitted changes and chats that are replying are left alone, and so is
a worktree whose folder no longer holds the chat's own checkout of its branch. The status line
says what was pruned and what was kept.

## Archiving

Chats can also be archived by hand with the archive button in the chat header (not while they're
replying); that keeps the worktree and branch until a later prune finds the branch merged.
Archived chats sit folded under **Archived** in the chat list with their transcripts. They take no
messages until unarchived: a banner with **Unarchive** takes the composer's place. A pruned chat's
next message after that starts a new worktree.
