# Branching

The repository keeps two long-lived branches:

| Branch | Holds |
|---|---|
| `main` | the current stable implementation |
| `feat/0.5.0` | the active migration and integration |

- Work goes straight onto the active branch, in small commits that each say one thing.
- A temporary branch is for what cannot go there, such as a fix that `main` needs on
  its own. Delete it, on GitHub and locally, with its worktree, as soon as it is merged.
- Before deleting a branch or a worktree, check that the branch has no commit that
  its target lacks (`git rev-list --count <target>..<branch>` prints `0`) and that
  the worktree is clean. This housekeeping needs no further approval.
- Merging to `main`, tagging and publishing still need the maintainer to ask.

When `feat/0.5.0` is merged, the next active branch takes its row.
