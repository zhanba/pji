use crate::error::PjiError;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub(crate) const WORKTREE_INCLUDE_FILE: &str = ".worktreeinclude";

/// Represents a single git worktree
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitWorktree {
    /// Path to the worktree directory
    pub path: PathBuf,
    /// Branch name (None for detached HEAD)
    pub branch: Option<String>,
    /// Current commit hash
    pub commit: String,
    /// Whether this is the main worktree (where .git is a directory)
    pub is_main: bool,
    /// Whether the worktree is locked
    pub locked: bool,
    /// Whether the worktree can be pruned
    pub prunable: bool,
}

impl GitWorktree {
    /// Get a display name for this worktree
    pub fn display_name(&self) -> String {
        if self.is_main {
            format!("{} (main)", self.branch.as_deref().unwrap_or("detached"))
        } else {
            self.branch
                .as_deref()
                .unwrap_or(&self.commit[..8.min(self.commit.len())])
                .to_string()
        }
    }
}

/// Collection of worktrees for a repository
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeList {
    /// The main worktree (where .git is a directory)
    pub main: GitWorktree,
    /// Linked worktrees
    pub linked: Vec<GitWorktree>,
}

impl WorktreeList {
    /// Returns all worktrees (main + linked)
    pub fn all(&self) -> Vec<&GitWorktree> {
        let mut result = vec![&self.main];
        result.extend(self.linked.iter());
        result
    }

    /// Returns true if there are any linked worktrees
    pub fn has_linked(&self) -> bool {
        !self.linked.is_empty()
    }

    /// Total count of worktrees
    pub fn count(&self) -> usize {
        1 + self.linked.len()
    }
}

/// Parse the porcelain output of `git worktree list --porcelain`
///
/// Example output:
/// ```text
/// worktree /path/to/main
/// HEAD abc123
/// branch refs/heads/main
///
/// worktree /path/to/feature
/// HEAD def456
/// branch refs/heads/feature
/// ```
fn parse_worktree_porcelain(output: &str) -> Vec<GitWorktree> {
    let mut worktrees = Vec::new();
    let mut current_path: Option<PathBuf> = None;
    let mut current_commit: Option<String> = None;
    let mut current_branch: Option<String> = None;
    let mut is_bare = false;
    let mut is_locked = false;
    let mut is_prunable = false;

    for line in output.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            // Save previous worktree if exists
            if let (Some(path), Some(commit)) = (current_path.take(), current_commit.take()) {
                if !is_bare {
                    worktrees.push(GitWorktree {
                        path,
                        branch: current_branch.take(),
                        commit,
                        is_main: worktrees.is_empty(),
                        locked: is_locked,
                        prunable: is_prunable,
                    });
                }
            }
            // Start new worktree
            current_path = Some(PathBuf::from(path));
            current_branch = None;
            is_bare = false;
            is_locked = false;
            is_prunable = false;
        } else if let Some(commit) = line.strip_prefix("HEAD ") {
            current_commit = Some(commit.to_string());
        } else if let Some(branch_ref) = line.strip_prefix("branch ") {
            // Branch format is "refs/heads/branch-name"
            if let Some(branch) = branch_ref.strip_prefix("refs/heads/") {
                current_branch = Some(branch.to_string());
            } else {
                current_branch = Some(branch_ref.to_string());
            }
        } else if line == "bare" {
            is_bare = true;
        } else if line == "locked" || line.starts_with("locked ") {
            is_locked = true;
        } else if line == "prunable" || line.starts_with("prunable ") {
            is_prunable = true;
        } else if line == "detached" {
            current_branch = None;
        }
    }

    // Don't forget the last worktree
    if let (Some(path), Some(commit)) = (current_path, current_commit) {
        if !is_bare {
            worktrees.push(GitWorktree {
                path,
                branch: current_branch,
                commit,
                is_main: worktrees.is_empty(),
                locked: is_locked,
                prunable: is_prunable,
            });
        }
    }

    worktrees
}

/// List all worktrees for a repository
///
/// # Arguments
/// * `repo_dir` - Path to the repository (can be main worktree or linked worktree)
///
/// # Returns
/// * `Ok(Some(WorktreeList))` if worktrees are found
/// * `Ok(None)` if the command succeeds but no worktrees are found
/// * `Err(PjiError)` if git cannot be executed or returns an error
pub(crate) fn list_worktrees(repo_dir: &PathBuf) -> Result<Option<WorktreeList>, PjiError> {
    let command = format!("git -C {} worktree list --porcelain", repo_dir.display());
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .arg("worktree")
        .arg("list")
        .arg("--porcelain")
        .output()?;

    if !output.status.success() {
        return Err(PjiError::GitCommand {
            command,
            stderr: command_error_output(&output),
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let worktrees = parse_worktree_porcelain(&stdout);

    if worktrees.is_empty() {
        return Ok(None);
    }

    let mut iter = worktrees.into_iter();
    let main = match iter.next() {
        Some(main) => main,
        None => return Ok(None),
    };
    let linked: Vec<GitWorktree> = iter.collect();

    Ok(Some(WorktreeList { main, linked }))
}

/// Check if a directory is a linked worktree (not the main worktree)
///
/// A linked worktree has a `.git` file (not directory) that points to the main repo.
pub(crate) fn is_linked_worktree(dir: &Path) -> bool {
    let git_path = dir.join(".git");
    // A linked worktree has .git as a file, not a directory
    git_path.is_file()
}

/// Fast filesystem check for whether a standard repository may have linked worktrees.
///
/// Returns `false` when `.git` is a directory whose `worktrees/` subdirectory is
/// missing or empty, allowing callers to skip spawning `git worktree list`.
pub(crate) fn may_have_linked_worktrees(repo_dir: &Path) -> bool {
    let dot_git = repo_dir.join(".git");
    if !dot_git.is_dir() {
        return true;
    }
    let worktrees_dir = dot_git.join("worktrees");
    std::fs::read_dir(worktrees_dir)
        .ok()
        .is_some_and(|mut entries| entries.next().is_some())
}

/// Get the main repository path from a worktree directory
///
/// For a linked worktree, this reads the `.git` file and follows the gitdir reference.
/// For a main worktree, this returns the same path.
pub(crate) fn get_main_repo_from_worktree(worktree_dir: &Path) -> Option<PathBuf> {
    let git_path = worktree_dir.join(".git");

    if git_path.is_dir() {
        // This is the main worktree
        return Some(worktree_dir.to_path_buf());
    }

    if git_path.is_file() {
        // This is a linked worktree, read the .git file
        let content = std::fs::read_to_string(&git_path).ok()?;
        // Format: "gitdir: /path/to/main/.git/worktrees/name" (or relative path in Git 2.48+)
        let gitdir = content.trim().strip_prefix("gitdir: ")?;
        let raw_path = PathBuf::from(gitdir);
        let gitdir_path = if raw_path.is_relative() {
            let joined = worktree_dir.join(raw_path);
            std::fs::canonicalize(&joined).unwrap_or(joined)
        } else {
            raw_path
        };

        // Navigate up from .git/worktrees/name to the main repo
        // .git/worktrees/name -> .git/worktrees -> .git -> repo
        let main_git_dir = gitdir_path.parent()?.parent()?.parent()?;
        return Some(main_git_dir.to_path_buf());
    }

    None
}

/// Add a new worktree
///
/// # Arguments
/// * `repo_dir` - Path to the repository
/// * `branch` - Branch name to checkout (or create with -b)
/// * `path` - Optional path for the worktree (defaults to {repo}.worktrees/{branch})
/// * `create_branch` - If true, create a new branch
/// * `base_branch` - Optional base branch for new branches (only used when create_branch is true)
///
/// # Returns
/// * `Ok(PathBuf)` - Path to the created worktree
/// * `Err(String)` - Error message
pub(crate) fn add_worktree(
    repo_dir: &PathBuf,
    branch: &str,
    path: Option<PathBuf>,
    create_branch: bool,
    base_branch: Option<&str>,
) -> Result<PathBuf, String> {
    // Determine worktree path
    let worktree_path = path.unwrap_or_else(|| get_default_worktree_path(repo_dir, branch));

    // Build the git worktree add command
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_dir).arg("worktree").arg("add");

    if create_branch {
        cmd.arg("-b").arg(branch);
    }

    cmd.arg(&worktree_path);

    if create_branch {
        // When creating a new branch, add the base branch (or use HEAD if not specified)
        if let Some(base) = base_branch {
            cmd.arg(base);
        }
    } else {
        cmd.arg(branch);
    }

    let output = cmd.output().map_err(|e| e.to_string())?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(stderr.to_string());
    }

    Ok(worktree_path)
}

/// Get the default worktree path for a given branch
///
/// # Arguments
/// * `repo_dir` - Path to the repository
/// * `branch` - Branch name
///
/// # Returns
/// * `PathBuf` - Default worktree path
pub(crate) fn get_default_worktree_path(repo_dir: &Path, branch: &str) -> PathBuf {
    let repo_name = repo_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo");
    let worktrees_dir = repo_dir
        .parent()
        .map(|p| p.join(format!("{}.worktrees", repo_name)))
        .unwrap_or_else(|| PathBuf::from(format!("{}.worktrees", repo_name)));

    // Sanitize branch name for filesystem (replace / with -)
    let safe_branch = branch.replace('/', "-");
    worktrees_dir.join(&safe_branch)
}

/// Remove a worktree
///
/// # Arguments
/// * `repo_dir` - Path to the repository
/// * `worktree_path` - Path to the worktree to remove
/// * `force` - If true, force removal even if the worktree is dirty
pub(crate) fn remove_worktree(
    repo_dir: &PathBuf,
    worktree_path: &PathBuf,
    force: bool,
) -> Result<(), String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_dir).arg("worktree").arg("remove");

    if force {
        cmd.arg("--force");
    }

    cmd.arg(worktree_path);

    let output = cmd.output().map_err(|e| e.to_string())?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(stderr.to_string());
    }

    // Clean up the default `<repo>.worktrees` container if removing this
    // worktree left it empty.
    if let Some(parent) = worktree_path.parent() {
        let is_default_container = parent
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".worktrees"));
        if is_default_container {
            let _ = crate::util::try_remove_empty_dir(parent);
        }
    }

    Ok(())
}

/// List local branches for a repository
///
/// # Arguments
/// * `repo_dir` - Path to the repository
///
/// # Returns
/// * `Vec<String>` - List of local branch names
pub(crate) fn list_local_branches(repo_dir: &PathBuf) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .arg("branch")
        .arg("--list")
        .arg("--format=%(refname:short)")
        .output();

    match output {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            stdout
                .lines()
                .filter(|line| !line.is_empty())
                .map(|line| line.to_string())
                .collect()
        }
        _ => Vec::new(),
    }
}

/// List remote branches for a repository
///
/// # Arguments
/// * `repo_dir` - Path to the repository
///
/// # Returns
/// * `Vec<String>` - List of remote branch names (e.g., "origin/main")
pub(crate) fn list_remote_branches(repo_dir: &PathBuf) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .arg("branch")
        .arg("-r")
        .arg("--format=%(refname:short)")
        .output();

    match output {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            stdout
                .lines()
                .filter(|line| !line.is_empty() && !line.contains("HEAD"))
                .map(|line| line.to_string())
                .collect()
        }
        _ => Vec::new(),
    }
}

/// Delete a local git branch (`git branch -d` or `-D` when `force` is true).
pub(crate) fn delete_branch(repo_dir: &Path, branch: &str, force: bool) -> Result<(), String> {
    let flag = if force { "-D" } else { "-d" };
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["branch", flag, branch])
        .output()
        .map_err(|e| e.to_string())?;

    if !output.status.success() {
        return Err(command_error_output(&output));
    }

    Ok(())
}

/// Copy gitignored files matching `<main_repo>/.worktreeinclude` into `worktree_path`.
///
/// Follows the `.worktreeinclude` specification:
/// - Pattern syntax matches `.gitignore` (`*`, `?`, `**`, `!` negation, `/` anchoring, `#` comments).
/// - Only files that match `.worktreeinclude` **and** are already ignored by Git's
///   standard ignore rules are copied, so tracked files are never touched or overwritten.
pub(crate) fn copy_worktree_includes(
    main_repo: &Path,
    worktree_path: &Path,
) -> Result<Vec<PathBuf>, PjiError> {
    let include_file = main_repo.join(WORKTREE_INCLUDE_FILE);
    if !include_file.is_file() {
        return Ok(Vec::new());
    }

    let ls_command = format!(
        "git -C {} ls-files --others --ignored --exclude-from={} -z",
        main_repo.display(),
        include_file.display()
    );
    let ls_output = Command::new("git")
        .arg("-C")
        .arg(main_repo)
        .arg("ls-files")
        .arg("--others")
        .arg("--ignored")
        .arg(format!("--exclude-from={}", include_file.display()))
        .arg("-z")
        .output()?;

    if !ls_output.status.success() {
        return Err(PjiError::GitCommand {
            command: ls_command,
            stderr: command_error_output(&ls_output),
        });
    }

    if ls_output.stdout.is_empty() {
        return Ok(Vec::new());
    }

    // Intersect with Git's standard ignore rules so only gitignored files are copied.
    let check_command = format!("git -C {} check-ignore --stdin -z", main_repo.display());
    let mut child = Command::new("git")
        .arg("-C")
        .arg(main_repo)
        .args(["check-ignore", "--stdin", "-z"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&ls_output.stdout)?;
    }
    let check_output = child.wait_with_output()?;
    // `git check-ignore` exits with status 1 when none of the paths are ignored.
    if !check_output.status.success() && check_output.status.code() != Some(1) {
        return Err(PjiError::GitCommand {
            command: check_command,
            stderr: command_error_output(&check_output),
        });
    }

    let mut copied = Vec::new();
    for raw_path in check_output.stdout.split(|&b| b == 0) {
        if raw_path.is_empty() {
            continue;
        }
        let rel = PathBuf::from(String::from_utf8_lossy(raw_path).as_ref());
        let src = main_repo.join(&rel);
        let dst = worktree_path.join(&rel);
        if !src.is_file() || dst.exists() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&src, &dst)?;
        copied.push(rel);
    }

    copied.sort();
    Ok(copied)
}

/// Prune stale worktree information
pub(crate) fn prune_worktrees(repo_dir: &PathBuf) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .arg("worktree")
        .arg("prune")
        .arg("-v")
        .output()
        .map_err(|e| e.to_string())?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(stderr.to_string());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.to_string())
}

fn command_error_output(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        format!("exit status {}", output.status)
    } else {
        stderr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_worktree_porcelain_single() {
        let output = r#"worktree /home/user/repo
HEAD abc123def456
branch refs/heads/main
"#;
        let worktrees = parse_worktree_porcelain(output);
        assert_eq!(worktrees.len(), 1);
        assert_eq!(worktrees[0].path, PathBuf::from("/home/user/repo"));
        assert_eq!(worktrees[0].branch, Some("main".to_string()));
        assert_eq!(worktrees[0].commit, "abc123def456");
        assert!(worktrees[0].is_main);
    }

    #[test]
    fn test_parse_worktree_porcelain_multiple() {
        let output = r#"worktree /home/user/repo
HEAD abc123
branch refs/heads/main

worktree /home/user/repo.worktrees/feature
HEAD def456
branch refs/heads/feature
"#;
        let worktrees = parse_worktree_porcelain(output);
        assert_eq!(worktrees.len(), 2);
        assert!(worktrees[0].is_main);
        assert!(!worktrees[1].is_main);
        assert_eq!(worktrees[1].branch, Some("feature".to_string()));
    }

    #[test]
    fn test_parse_worktree_porcelain_detached() {
        let output = r#"worktree /home/user/repo
HEAD abc123
branch refs/heads/main

worktree /home/user/repo.worktrees/detached
HEAD def456
detached
"#;
        let worktrees = parse_worktree_porcelain(output);
        assert_eq!(worktrees.len(), 2);
        assert!(worktrees[1].branch.is_none());
    }

    #[test]
    fn test_parse_worktree_porcelain_locked() {
        let output = r#"worktree /home/user/repo
HEAD abc123
branch refs/heads/main

worktree /home/user/repo.worktrees/locked-wt
HEAD def456
branch refs/heads/locked-branch
locked
"#;
        let worktrees = parse_worktree_porcelain(output);
        assert_eq!(worktrees.len(), 2);
        assert!(worktrees[1].locked);
    }

    #[test]
    fn test_worktree_display_name() {
        let main_wt = GitWorktree {
            path: PathBuf::from("/repo"),
            branch: Some("main".to_string()),
            commit: "abc123".to_string(),
            is_main: true,
            locked: false,
            prunable: false,
        };
        assert_eq!(main_wt.display_name(), "main (main)");

        let linked_wt = GitWorktree {
            path: PathBuf::from("/repo.worktrees/feature"),
            branch: Some("feature".to_string()),
            commit: "def456".to_string(),
            is_main: false,
            locked: false,
            prunable: false,
        };
        assert_eq!(linked_wt.display_name(), "feature");

        let detached_wt = GitWorktree {
            path: PathBuf::from("/repo.worktrees/detached"),
            branch: None,
            commit: "abc123def456".to_string(),
            is_main: false,
            locked: false,
            prunable: false,
        };
        assert_eq!(detached_wt.display_name(), "abc123de");
    }

    #[test]
    fn copy_worktree_includes_copies_only_gitignored_matching_files() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("pji-wt-include-{nanos}"));
        let main_repo = base.join("main");
        let target_wt = base.join("wt");
        std::fs::create_dir_all(&main_repo).unwrap();
        std::fs::create_dir_all(&target_wt).unwrap();

        let run_git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&main_repo)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {:?} failed", args);
        };

        run_git(&["init", "-q"]);
        std::fs::write(
            main_repo.join(".gitignore"),
            ".env\n.env.*\nconfig/*.local.json\nsecret.txt\n",
        )
        .unwrap();
        std::fs::write(
            main_repo.join(".worktreeinclude"),
            "# copy env and local config\n.env\n.env.*\n!.env.example\nconfig/*.local.json\ntracked.txt\nunignored.txt\n",
        )
        .unwrap();
        std::fs::write(main_repo.join("tracked.txt"), "tracked").unwrap();
        std::fs::write(main_repo.join(".env"), "SECRET=1").unwrap();
        std::fs::write(main_repo.join(".env.local"), "LOCAL=1").unwrap();
        std::fs::write(main_repo.join(".env.example"), "EXAMPLE=1").unwrap();
        std::fs::write(main_repo.join("secret.txt"), "not in include").unwrap();
        std::fs::write(main_repo.join("unignored.txt"), "not gitignored").unwrap();
        std::fs::create_dir_all(main_repo.join("config")).unwrap();
        std::fs::write(main_repo.join("config/app.local.json"), "{}").unwrap();

        run_git(&["add", ".gitignore", ".worktreeinclude", "tracked.txt"]);

        let copied = copy_worktree_includes(&main_repo, &target_wt).unwrap();

        assert_eq!(
            copied,
            vec![
                PathBuf::from(".env"),
                PathBuf::from(".env.local"),
                PathBuf::from("config/app.local.json"),
            ]
        );
        assert_eq!(
            std::fs::read_to_string(target_wt.join(".env")).unwrap(),
            "SECRET=1"
        );
        assert_eq!(
            std::fs::read_to_string(target_wt.join("config/app.local.json")).unwrap(),
            "{}"
        );
        assert!(!target_wt.join(".env.example").exists());
        assert!(!target_wt.join("secret.txt").exists());
        assert!(!target_wt.join("unignored.txt").exists());
        assert!(!target_wt.join("tracked.txt").exists());

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn remove_worktree_cleans_up_empty_worktrees_container() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base =
            std::env::temp_dir().join(format!("pji-wt-remove-{}-{nanos}", std::process::id()));
        let main_repo = base.join("demo");
        std::fs::create_dir_all(&main_repo).unwrap();

        let run_git = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&main_repo)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
        };

        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test"]);
        std::fs::write(main_repo.join("README.md"), "hello").unwrap();
        run_git(&["add", "README.md"]);
        run_git(&["commit", "-q", "-m", "init"]);

        let wt1 = add_worktree(&main_repo, "feat-1", None, true, None).unwrap();
        let wt2 = add_worktree(&main_repo, "feat-2", None, true, None).unwrap();
        let container = base.join("demo.worktrees");
        assert!(container.is_dir());

        remove_worktree(&main_repo, &wt1, false).unwrap();
        assert!(!wt1.exists());
        assert!(container.is_dir());

        remove_worktree(&main_repo, &wt2, false).unwrap();
        assert!(!wt2.exists());
        assert!(!container.exists());

        std::fs::remove_dir_all(&base).unwrap();
    }
}
