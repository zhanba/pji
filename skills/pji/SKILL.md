---
name: pji
description: Manage, locate, clone, organize, and prune local Git repositories and Git worktrees using the pji CLI or the pji Rust library. Use when the user asks to find or jump to a local repo, clone a repo into their organized workspace ($ROOT/<host>/<owner>/<repo>), list or scan repos, create/switch/remove git worktrees via pji, audit or clean up stale/idle repositories, open a repo/PR/issue in the browser, or integrate pji into a Rust project.
license: MIT
compatibility: Requires git and the pji CLI on PATH (install with `cargo install pji` or `brew install zhanba/tap/pji`).
---

# Using `pji`

`pji` organizes Git repositories under one or more root directories using the deterministic layout:

```text
$ROOT/<hostname>/<owner>/<repo>/
```

Worktrees created by `pji` default to a sibling directory:

```text
$ROOT/<hostname>/<owner>/<repo>.worktrees/<sanitized-branch>/
```

## Core Rules for AI Agents

1. **Non-interactive mode is automatic (and can be forced with `-n`)**:
   - `pji` automatically switches to non-interactive mode whenever stdin, stdout, or stderr is not a TTY. Passing `-n` / `--non-interactive` makes this explicit and safe in any environment.
   - Never rely on interactive fuzzy selectors (`FuzzySelect`, `MultiSelect`, `Confirm`) from an agent shell.
2. **Path-printing commands instead of shell handoff**:
   - In non-interactive mode, `pji find <query>` and `pji wt sw <query>` print the resolved absolute path to stdout instead of spawning a shell. Capture it with `$(...)` or pass it to subsequent commands:
     ```sh
     REPO_DIR="$(pji -n find zhanba/pji)"
     git -C "$REPO_DIR" status -sb
     ```
3. **Disambiguate queries and roots**:
   - Non-interactive commands fail if multiple repositories or worktrees match. Prefer `owner/repo` over bare repo names.
   - If multiple roots are configured, pass `--root <DIR>` to select one explicitly.
4. **Treat destructive operations carefully**:
   - `pji remove`, `pji wt remove`, `pji stale --prune`, and `pji clean` delete files or metadata.
   - Never run destructive commands unless the user explicitly asked for deletion.
   - In non-interactive mode, destructive commands require `-y` / `--yes`.
   - Never run `pji clean` unless the user explicitly wants to wipe all `pji` configuration and metadata.

## Command Quick Reference

| Task | Command (Agent / Non-Interactive) |
| --- | --- |
| Find a repository's local path | `pji -n find <owner/repo>` |
| List all repository paths (by last opened) | `pji list` |
| List repos with worktree & open counts | `pji list -l` |
| Clone and register a repository | `pji -n [--root <DIR>] add <git-url>` |
| Discover existing repos under configured roots | `pji scan` |
| Add a root directory | `pji -n config <DIR>` |
| Remove a repository (disk + metadata) | `pji -n [--root <DIR>] remove <owner/repo> --yes` |
| List worktrees (current repo or by query) | `pji wt list [query]` |
| Resolve a worktree path | `pji -n wt sw <query>` |
| Create a worktree from an existing branch | `pji -n wt add <branch> [--path <PATH>]` |
| Create a worktree on a new branch | `pji -n wt add <branch> --new-branch [-b <base>] [--path <PATH>]` |
| Remove a worktree | `pji -n wt remove <worktree> [--force] --yes` |
| Clean up stale git worktree refs | `pji wt prune` |
| Inspect idle/stale repositories (JSON) | `pji stale --json [--days N] [--limit N] [--size]` |
| Prune only safe (unguarded) stale repos | `pji -n stale --prune --yes [--days N]` |
| Open repo / PR / issue in browser | `pji open [repo]` / `pji open pr [N]` / `pji open issue [N]` |

## Common Workflows

### 1. Locate an Existing Local Repository

Instead of guessing directories under `~`, query `pji` first:

```sh
# Exact or unique match (recommended: owner/repo)
pji -n find zhanba/pji

# If unsure of the exact name, list all registered repositories
pji list
pji list -l
```

If a repository exists on disk under a configured root but is missing from `pji list`, run `pji scan` to register it.

### 2. Clone a Repository into the Organized Workspace

```sh
# Single root configured
pji -n add git@github.com:zhanba/pji.git

# Multiple roots configured
pji -n --root ~/pji add https://github.com/zhanba/pji.git
```

### 3. Work with Git Worktrees (`pji wt`)

Run `pji wt` commands from inside the target repository (or pass a repo query to `pji wt list <query>`):

```sh
# Inspect existing worktrees
pji wt list

# Create a new branch + worktree based on main
pji -n wt add feat/my-task --new-branch -b main

# Resolve an existing worktree path
WT_DIR="$(pji -n wt sw feat/my-task)"

# Remove a finished worktree (add --force only if user accepts discarding changes)
pji -n wt remove feat/my-task --yes
pji wt prune
```

### 4. Audit and Prune Stale Repositories (`pji stale`)

Always inspect with `--json` before proposing or executing any deletion:

```sh
pji stale --json --days 180 --size
```

Key fields in the JSON report:
- `entries`: stale repositories sorted with `clone_only` (single reflog entry, never worked in) first, then longest `idle_days` first.
- `entries[].guards`: safety guards protecting local work:
  - `dirty` — uncommitted working tree changes
  - `unpushed` — local commits not reachable from any remote
  - `no-remote` — no remote configured (local copy is the only copy)
  - `linked-worktrees` — linked worktrees still point at this repository
  - `unknown` — a safety check failed; treated as unsafe
- `missing`: repositories registered in `pji` whose directory no longer exists on disk.

When the user asks to prune stale repos:
- Summarize `entries` (distinguishing safe vs. guarded repos and reclaimable size) and `missing` repos first.
- Only after confirmation, run:
  ```sh
  pji -n stale --prune --yes --days 180
  ```
- Note: `pji -n stale --prune --yes` **only deletes unguarded repositories** (entries with empty `guards`) and unregisters `missing` entries. Guarded repositories are never deleted automatically.

## Troubleshooting Non-Interactive Errors

| Error / Situation | Resolution |
| --- | --- |
| Multiple repositories match `<query>` | Narrow the query to `owner/repo` (or full URL / path fragment) |
| Same repo exists under multiple roots | Add `--root <DIR>` |
| `no pji roots found in non-interactive mode` | Run `pji -n config <DIR>` or pass `--root <DIR>` |
| Repository exists on disk but not found | Run `pji scan` |
| `--prune` fails in non-interactive mode | Inspect with `pji stale --json` first; pass `--yes` only with user approval |

## Using `pji` as a Rust Library

When integrating `pji` into a Rust application (`pji` crate), use `pji::Pji` as the entry point:

- **Load & persist**: `Pji::load()?`, mutate state, then call `pji.save()?` explicitly (mutating methods do not auto-save).
- **Query repos**: `pji.repositories()`, `pji.repositories_by_last_opened()`, `pji.repositories_by_frecency()`, `pji.find_repositories(query)`, `pji.resolve_repository(path)`.
- **Manage repos**: `Pji::parse_git_url(url)`, `Pji::repository_path(root, &git)`, `pji.clone_repository(url, root)`, `pji.unregister_repository(url, root)`, `pji.scan()`, `pji.record_open(dir)`.
- **Stale analysis**: `pji.stale(&StaleOptions { min_idle_days, limit, with_size }) -> StaleReport`.
- **Worktrees**: `pji.list_worktrees(dir)`, `Pji::default_worktree_path(dir, branch)`, `pji.add_worktree(AddWorktreeRequest { .. })`, `pji.remove_worktree(RemoveWorktreeRequest { .. })`, `pji.prune_worktrees(dir)`.
