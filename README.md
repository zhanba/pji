# pji

[![Crates.io](https://img.shields.io/crates/v/pji.svg)](https://crates.io/crates/pji)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)

Git repos, organized

## Install

```sh
cargo install pji
```

or

```sh
brew install zhanba/tap/pji
```

### Shell Integration (Optional, Recommended)

Without shell integration, jumping to a repository spawns a subshell. Add one line to your shell config so `pji` changes directory directly in your current shell (while keeping interactive fuzzy search):

```sh
# ~/.zshrc
eval "$(pji init zsh)"

# ~/.bashrc
eval "$(pji init bash)"

# ~/.config/fish/config.fish
pji init fish | source
```

You can also generate Tab completions with `pji completions <zsh|bash|fish>`.

## Usage

### Global Options

| Option | Description |
|--------|-------------|
| `-n, --non-interactive` | Force non-interactive mode. This is also enabled automatically when stdin, stdout, or stderr is not attached to a terminal |
| `--root <DIR>` | Select a root directory without prompting |

### Commands

| Command | Description |
|---------|-------------|
| `pji [QUERY]` | Fuzzy find and cd into a repository (default, ranked by frecency) |
| `pji add <URL\|OWNER/REPO>` | Clone and register a repository (`--depth N`, `--cd`) |
| `pji remove [QUERY] [-y]` | Select and remove a repository |
| `pji list [-l\|--json] [--sort ...]` | List repositories (`-l` table, `--json`, `--sort recent\|frecency\|name\|opens`) |
| `pji status [-a] [--json]` | Parallel git health overview (dirty, ahead/behind, stashes, worktrees) |
| `pji scan` | Discover and add existing repositories (including GitLab subgroups) |
| `pji stale [OPTIONS]` | Find (and optionally prune) repositories with no recent git activity |
| `pji skill <SUBCOMMAND>` | Show, install, or uninstall the bundled AI agent skill |
| `pji config [show\|add\|remove\|set]` | View or edit root directories and default host/protocol |
| `pji init <zsh\|bash\|fish>` | Print shell integration wrapper for direct `cd` |
| `pji completions <SHELL>` | Generate shell completion scripts |
| `pji clean` | Remove pji metadata and config |

### Open in Browser

| Command | Description |
|---------|-------------|
| `pji open [REPO]` | Open repository homepage |
| `pji open pr [NUMBER]` | Open pull request page |
| `pji open issue [NUMBER]` | Open issue page |

### Worktree Management (`pji wt`)

| Command | Description |
|---------|-------------|
| `pji wt` | Switch between worktrees (default) |
| `pji wt add [BRANCH] [--no-include]` | Create a worktree (auto-copies matching ignored files via `.worktreeinclude`) |
| `pji wt list [QUERY] [--json]` | List all worktrees |
| `pji wt remove [WORKTREE] [-d] [-f] [-y]` | Remove a worktree (`-d` also deletes its local branch) |
| `pji wt prune` | Clean up stale worktree info |

#### `.worktreeinclude`

If a repository has a `.worktreeinclude` file at its root (using standard `.gitignore` syntax, including `#` comments and `!` negation), `pji wt add` automatically copies files that match **both** `.worktreeinclude` and Git's ignore rules (such as `.env` or `.env.local`) from the main repository into the newly created worktree. Tracked files are never overwritten. Pass `--no-include` to skip copying.

### Repository Health (`pji status`)

Check dirty working trees, unpushed/behind commits, stashes, and linked worktrees across all registered repositories in parallel:

```sh
pji status          # Only show repositories that need attention
pji status --all    # Include clean repositories
pji status --json   # Machine-readable JSON report
```

### Stale Repositories (`pji stale`)

Find repositories that have had no git activity for a given number of days (default: `180`), ranked with clone-only repositories first and longest idle first:

```sh
pji stale                    # Idle for 180+ days
pji stale -d 90 -l 20 --size # Custom idle threshold, limit, and disk size
pji stale --json             # Machine-readable JSON report
pji stale --prune            # Interactively select and delete stale repos
pji -n stale --prune --yes   # Non-interactively delete only unguarded stale repos
```

Before deleting, `pji stale` checks safety guards (`dirty`, `unpushed`, `no-remote`, linked worktrees, or unreadable checks). Guarded repositories are never auto-selected or deleted by `--prune --yes`.

### Agent Skill (`pji skill`)

`pji` ships an [Agent Skill](https://agentskills.io) (`skills/pji/SKILL.md`) that teaches AI coding agents (Claude Code, Codex, Cursor, Antigravity, OpenCode, etc.) how to use `pji` reliably in non-interactive mode—locating repositories, cloning into organized roots, managing worktrees, auditing stale repos with `--json`, and using the Rust library API.

Choose whichever installation method fits your workflow:

**1. Via the built-in CLI (bundled in the `pji` binary, no Node/network needed):**

```sh
# Install to the universal Agent Skills directory (~/.agents/skills/pji/SKILL.md)
pji skill install

# Target specific agents (claude, codex, cursor, antigravity, agents, or all)
pji skill install --agent claude --agent codex
pji skill install --agent all

# Install into the current project (e.g. .agents/skills/pji/SKILL.md)
pji skill install --project

# Install into a custom skills directory (<DIR>/pji/SKILL.md)
pji skill install --dir ./my-skills

# Inspect bundled skill, check status/paths, or uninstall
pji skill show
pji skill path --agent all
pji skill uninstall --agent all
```

**2. Via `skills` CLI (directly from GitHub, works before installing `pji`):**

```sh
npx skills add zhanba/pji
```

### Non-Interactive Mode

pji automatically runs in non-interactive mode when stdin, stdout, or stderr is
not attached to a terminal, such as in scripts, CI, command substitution, pipes,
or redirected output. You can also force this behavior with `-n` or
`--non-interactive`.

In non-interactive mode, pji never opens prompts or fuzzy selectors. Commands
that normally switch into a repository or worktree print the target path instead
of opening a shell, so they can be used from scripts:

```sh
cd "$(pji find pji)"
cd "$(pji wt sw feature/login)"
```

If an operation would require a choice, pji fails and asks for more specific
input. For example, use a narrower query when multiple repositories or
worktrees match. If multiple roots are configured, pass `--root <DIR>` to choose
one explicitly.

Destructive commands still require explicit confirmation. In non-interactive
mode, pass `--yes` for commands such as `pji remove` or `pji wt remove`.

To remove a repository from a script, use a query that uniquely identifies it:

```sh
pji -n remove <QUERY> --yes
```

`QUERY` may be a repository name, `owner/repo`, URL, or path fragment. If the
same repository exists under multiple roots, add `--root <DIR>` to disambiguate.
Using `owner/repo` is recommended for readable, stable scripts.

In interactive mode, `pji remove` opens a fuzzy repository selector. An optional
query can pre-filter the list by repository name, owner, URL, or path, so the
full Git URL is no longer required:

```sh
pji remove
pji remove pji
```

```sh
pji -n find pji
pji -n --root ~/pji add git@github.com:zhanba/pji.git
pji -n remove zhanba/pji --yes
pji -n wt add feature/login --path ../pji.worktrees/feature-login
pji -n wt remove feature/login --yes
```

## Library API

`pji` also exposes a small, stable API for other Rust apps. Use `Pji` as the
entry point; internal CLI modules are not part of the public contract. The
CLI's interactive and non-interactive behavior is handled by the binary, so
library callers should make their own selection and confirmation decisions.

The API is split into a few groups:

- State: `Pji::load`, `Pji::save`, `Pji::roots`, `Pji::add_root`,
  `Pji::remove_root`, `Pji::default_host`, `Pji::default_protocol`,
  `Pji::repositories`, `Pji::repositories_by_last_opened`, and
  `Pji::repositories_by_frecency` read and write pji's config and metadata.
- Repository helpers: `GitUrl::parse`, `Pji::parse_git_url`,
  `Pji::expand_git_url`, and `Pji::repository_path` parse URLs (including
  GitLab subgroups and `owner/repo` shorthand) and compute pji's on-disk layout
  without running git.
- Repository operations: `clone_repository`, `clone_repository_with_options`,
  `unregister_repository`, `is_repository_registered`, `find_repositories`,
  `scan`, `status`, `stale`, `resolve_repository`, `record_open`, and
  `mark_repository_opened` manage repository metadata, health/activity analysis,
  and discovery.
- Worktree operations: `list_worktrees`, `default_worktree_path`,
  `add_worktree`, `copy_worktree_includes`, `remove_worktree`, `delete_branch`,
  `prune_worktrees`, `local_branches`, and `remote_branches` wrap git worktree
  and branch commands.

Methods that mutate config or metadata do not automatically save every change.
Call `pji.save()?` after changes you want to persist. Methods that run git
commands return `PjiError::GitCommand` if git exits unsuccessfully.

```rust
use pji::{AddWorktreeRequest, GitUrl, Pji, PjiError};

fn main() -> Result<(), PjiError> {
    let mut pji = Pji::load()?;

    let root = Pji::default_root()?;
    pji.add_root(&root);
    pji.save()?;

    let git = GitUrl::parse("git@github.com:zhanba/pji.git")?;
    let repo_path = Pji::repository_path(&root, &git);
    println!("{}", repo_path.display());

    if !pji.is_repository_registered(&git.original, &root)? {
        pji.clone_repository(&git.original, &root)?;
        pji.save()?;
    }

    let matches = pji.find_repositories("pji");
    for repo in &matches {
        println!("{}", repo.dir.display());
    }

    if let Some(repo) = matches.first() {
        let worktree_path = Pji::default_worktree_path(&repo.dir, "feature/login");
        pji.add_worktree(AddWorktreeRequest {
            repo_dir: repo.dir.clone(),
            branch: "feature/login".to_string(),
            path: Some(worktree_path),
            create_branch: true,
            base_branch: Some("main".to_string()),
        })?;
    }

    pji.scan()?;
    pji.save()?;

    Ok(())
}
```

### Directory Structure

```
$ROOT/
├── github.com/
│   └── user/
│       └── repo/
└── gitlab.com/
    └── user/
        └── repo/
```

## Inspired By

- [projj](https://github.com/popomore/projj)

## License

MIT
