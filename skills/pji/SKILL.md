---
name: pji
description: Manage, locate, clone, organize, audit, and prune local Git repositories and Git worktrees using the pji CLI or the pji Rust library. Use when the user asks to find or jump to a local repo, clone a repo into their organized workspace ($ROOT/<host>/<owner>/<repo>), check git status across all repos, list or scan repos, create/switch/remove git worktrees (including .worktreeinclude ignored-file copying), audit or clean up stale/idle repositories, open a repo/PR/issue in the browser, configure shell integration, or integrate pji into a Rust project.
license: MIT
compatibility: Requires git and the pji CLI on PATH (install with `cargo install pji` or `brew install zhanba/tap/pji`).
---

# Using `pji`

`pji` organizes Git repositories under one or more root directories using the deterministic layout:

```text
$ROOT/<hostname>/<owner>/<repo>/
# GitLab subgroups are preserved:
$ROOT/<hostname>/<org>/<team>/<repo>/
```

Worktrees created by `pji` default to a sibling directory:

```text
$ROOT/<hostname>/<owner>/<repo>.worktrees/<sanitized-branch>/
```

## Core Rules for AI Agents

1. **Non-interactive mode is automatic (and can be forced with `-n`)**:
   - `pji` automatically switches to non-interactive mode whenever stdin, stdout, or stderr is not a TTY. Passing `-n` / `--non-interactive` makes this explicit and safe in any environment.
   - Never rely on interactive fuzzy selectors (`FuzzySelect`, `MultiSelect`, `Confirm`) from an agent shell.
2. **Prefer `--json` for inspection**:
   - Use `pji list --json`, `pji status --json`, `pji stale --json`, `pji wt list --json`, and `pji config show --json` instead of parsing human tables.
3. **Path-printing commands instead of shell handoff**:
   - In non-interactive mode, `pji find <query>` and `pji wt sw <query>` print the resolved absolute path to stdout instead of spawning a shell. Capture it with `$(...)` or pass it to subsequent commands:
     ```sh
     REPO_DIR="$(pji -n find zhanba/pji)"
     git -C "$REPO_DIR" status -sb
     ```
4. **Disambiguate queries and roots**:
   - Non-interactive commands prefer a unique exact match (`owner/repo`, repo name, or branch name) when substring matches collide, and fail if still ambiguous. Prefer `owner/repo`.
   - If multiple roots are configured, pass `--root <DIR>` to select one explicitly.
5. **Treat destructive operations carefully**:
   - `pji remove`, `pji wt remove`, `pji stale --prune`, and `pji clean` delete files or metadata.
   - Never run destructive commands unless the user explicitly asked for deletion.
   - In non-interactive mode, destructive commands require `-y` / `--yes`.
   - Never run `pji clean` unless the user explicitly wants to wipe all `pji` configuration and metadata.

## Command Quick Reference

| Task | Command (Agent / Non-Interactive) |
| --- | --- |
| Find a repository's local path | `pji -n find <owner/repo>` |
| List all repositories as JSON | `pji list --json [--sort recent\|frecency\|name\|opens]` |
| List repository paths or table | `pji list` / `pji list -l` |
| Check dirty/ahead/behind/stash/worktree health | `pji status --json [--all]` |
| Clone and register a repository (URL or shorthand) | `pji -n [--root <DIR>] add <url-or-owner/repo> [--depth N]` |
| Discover existing repos (incl. GitLab subgroups) | `pji scan` |
| Show / update configuration | `pji config show --json` / `pji -n config add <DIR>` / `pji config remove <DIR>` |
| Set shorthand clone defaults | `pji config set --default-host <HOST> --default-protocol <ssh\|https>` |
| Remove a repository (disk + metadata) | `pji -n [--root <DIR>] remove <owner/repo> --yes` |
| List worktrees as JSON | `pji wt list [query] --json` |
| Resolve a worktree path | `pji -n wt sw <query>` |
| Create a worktree (copies `.worktreeinclude` files) | `pji -n wt add <branch> [--new-branch] [-b <base>] [--path <PATH>] [--no-include]` |
| Remove a worktree (and optionally delete branch) | `pji -n wt remove <worktree> [-d] [--force] --yes` |
| Clean up stale git worktree refs | `pji wt prune` |
| Inspect idle/stale repositories (JSON) | `pji stale --json [--days N] [--limit N] [--size]` |
| Prune only safe (unguarded) stale repos | `pji -n stale --prune --yes [--days N]` |
| Open repo / PR / issue in browser | `pji open [repo]` / `pji open pr [N]` / `pji open issue [N]` |
| Shell integration (cd in parent shell) | `pji init <zsh\|bash\|fish>` / `pji completions <shell>` |

## Common Workflows

### 1. Locate & Inspect Local Repositories

```sh
# Structured listing (sorted by frecency or recency)
pji list --json --sort frecency

# Fast parallel health check across all repos (dirty, ahead/behind, stashes, worktrees)
pji status --json

# Resolve a single repository path
pji -n find zhanba/pji
```

If a repository exists on disk under a configured root but is missing from `pji list`, run `pji scan` to register it.

### 2. Clone a Repository into the Organized Workspace

`pji add` accepts full SSH/HTTPS URLs (with or without `.git`), GitLab subgroup URLs, or `owner/repo` shorthand (expanded using `default_host` and `default_protocol` from `pji config show`):

```sh
# Shorthand (defaults to git@github.com:zhanba/pji.git)
pji -n add zhanba/pji

# Shallow clone for quick inspection
pji -n add https://github.com/owner/repo --depth 1

# Multiple roots configured
pji -n --root ~/pji add git@gitlab.com:org/team/service.git
```

### 3. Work with Git Worktrees (`pji wt`) & `.worktreeinclude`

Run `pji wt` commands from inside the target repository (or pass a repo query to `pji wt list <query>`):

```sh
# Inspect existing worktrees as JSON
pji wt list --json

# Create a new branch + worktree based on main (auto-copies matching gitignored files via .worktreeinclude)
WT_DIR="$(pji -n wt add feat/my-task --new-branch -b main)"

# Resolve an existing worktree path
WT_DIR="$(pji -n wt sw feat/my-task)"

# Remove a finished worktree and delete its merged local branch
pji -n wt remove feat/my-task --delete-branch --yes
pji wt prune
```

**`.worktreeinclude` behavior**:
- If `<main-repo>/.worktreeinclude` exists, `pji wt add` automatically copies files that match **both** `.worktreeinclude` (using `.gitignore` syntax, including `!` negation) **and** Git's standard ignore rules (e.g. `.env`, `.env.local`).
- Tracked files are never overwritten. Pass `--no-include` to skip copying.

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
| Multiple repositories match `<query>` | Use exact `owner/repo` (or full URL / path) |
| Same repo exists under multiple roots | Add `--root <DIR>` |
| `no pji roots found in non-interactive mode` | Run `pji -n config add <DIR>` or pass `--root <DIR>` |
| Repository exists on disk but not found | Run `pji scan` |
| `--prune` fails in non-interactive mode | Inspect with `pji stale --json` first; pass `--yes` only with user approval |

## Using `pji` as a Rust Library

When integrating `pji` into a Rust application (`pji` crate), use `pji::Pji` as the entry point:

- **Load & persist**: `Pji::load()?`, mutate state, then call `pji.save()?` explicitly (mutating methods do not auto-save).
- **Config**: `pji.roots()`, `pji.add_root(...)`, `pji.remove_root(...)`, `pji.default_host()`, `pji.default_protocol()`, `pji.expand_git_url(input)`.
- **Query repos**: `pji.repositories()`, `pji.repositories_by_last_opened()`, `pji.repositories_by_frecency()`, `pji.find_repositories(query)`, `pji.resolve_repository(path)`.
- **Manage repos**: `Pji::parse_git_url(url)`, `Pji::repository_path(root, &git)`, `pji.clone_repository_with_options(url, root, &CloneOptions { .. })`, `pji.unregister_repository(url, root)`, `pji.scan()`, `pji.record_open(dir)`.
- **Health & stale analysis**: `pji.status(&StatusOptions { .. }) -> StatusReport`, `pji.stale(&StaleOptions { .. }) -> StaleReport`.
- **Worktrees**: `pji.list_worktrees(dir)`, `Pji::default_worktree_path(dir, branch)`, `pji.add_worktree(AddWorktreeRequest { .. })`, `pji.copy_worktree_includes(repo_dir, wt_dir)`, `pji.remove_worktree(RemoveWorktreeRequest { .. })`, `pji.delete_branch(dir, branch, force)`, `pji.prune_worktrees(dir)`.
