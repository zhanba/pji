//! Repository activity probes used to identify stale repositories.
//!
//! Signals are taken from git's own bookkeeping rather than from pji's usage
//! counters, for two reasons:
//!
//! 1. **They are retroactive.** A counter only starts collecting the day it
//!    ships; git has been recording checkouts, commits and pulls all along.
//! 2. **They see activity outside of pji.** A repository entered with a plain
//!    `cd` or opened directly in an editor never reaches pji, and would
//!    otherwise look abandoned.
//!
//! Probes are split in two tiers. [`local_activity`] only touches the
//! filesystem and is cheap enough to run over every known repository. The
//! `git`-backed probes below spawn a process each and are meant to run only on
//! the handful of repositories that the cheap tier already flagged.

use chrono::{DateTime, TimeZone, Utc};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Filesystem-only activity signals for a repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LocalActivity {
    /// Modification time of `.git/HEAD`, updated by checkouts and branch switches.
    pub(crate) head_touched_at: Option<DateTime<Utc>>,
    /// Number of entries in the HEAD reflog.
    pub(crate) ops: usize,
    /// Timestamp of the most recent HEAD reflog entry.
    pub(crate) last_op_at: Option<DateTime<Utc>>,
}

impl LocalActivity {
    /// Most recent moment this repository is known to have been touched.
    pub(crate) fn last_activity(&self) -> Option<DateTime<Utc>> {
        max_opt(self.head_touched_at, self.last_op_at)
    }

    /// True when the reflog holds exactly one entry, i.e. the clone itself and
    /// nothing since. This is a much stronger signal than age alone: the
    /// repository was never actually worked in.
    ///
    /// An empty reflog (0 entries) is deliberately *not* treated as clone-only,
    /// because it means the reflog is missing or disabled and we simply do not
    /// know how the repository was used.
    pub(crate) fn is_clone_only(&self) -> bool {
        self.ops == 1
    }
}

/// Collect the cheap, filesystem-only signals for `repo_dir`.
pub(crate) fn local_activity(repo_dir: &Path) -> LocalActivity {
    let Some(git_dir) = git_dir(repo_dir) else {
        return LocalActivity::default();
    };

    let (ops, last_op_at) = match fs::read_to_string(git_dir.join("logs").join("HEAD")) {
        Ok(content) => parse_reflog(&content),
        Err(_) => (0, None),
    };

    LocalActivity {
        head_touched_at: file_modified_at(&git_dir.join("HEAD")),
        ops,
        last_op_at,
    }
}

/// Resolve the git directory for a repository, following the `gitdir:` pointer
/// used by linked worktrees (both absolute and relative paths).
fn git_dir(repo_dir: &Path) -> Option<PathBuf> {
    let dot_git = repo_dir.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }

    let content = fs::read_to_string(&dot_git).ok()?;
    let gitdir = content.trim().strip_prefix("gitdir: ")?;
    let path = PathBuf::from(gitdir);
    if path.is_relative() {
        Some(repo_dir.join(path))
    } else {
        Some(path)
    }
}

fn file_modified_at(path: &Path) -> Option<DateTime<Utc>> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    Some(DateTime::<Utc>::from(modified))
}

/// Count reflog entries and find the newest timestamp.
///
/// Each line looks like:
///
/// ```text
/// <old-sha> <new-sha> Name <mail@example.com> 1690000000 +0800\tclone: from ...
/// ```
///
/// The author name may contain spaces, so timestamp and timezone are read from
/// the end of the section preceding the tab.
fn parse_reflog(content: &str) -> (usize, Option<DateTime<Utc>>) {
    let mut ops = 0;
    let mut last_op_at = None;

    for line in content.lines() {
        if line.trim().is_empty() {
            continue;
        }
        ops += 1;
        // Entries are appended chronologically, so the last parsable one wins.
        if let Some(timestamp) = parse_reflog_timestamp(line) {
            last_op_at = Some(timestamp);
        }
    }

    (ops, last_op_at)
}

fn parse_reflog_timestamp(line: &str) -> Option<DateTime<Utc>> {
    let header = line.split('\t').next()?;
    let mut fields = header.split_whitespace().rev();
    let _timezone = fields.next()?;
    let seconds: i64 = fields.next()?.parse().ok()?;
    Utc.timestamp_opt(seconds, 0).single()
}

/// Timestamp of the most recent commit, or `None` when the repository has no
/// commits or git cannot be run.
pub(crate) fn last_commit_at(repo_dir: &Path) -> Option<DateTime<Utc>> {
    let stdout = git_stdout(repo_dir, &["log", "-1", "--format=%ct"])?;
    let seconds: i64 = stdout.trim().parse().ok()?;
    Utc.timestamp_opt(seconds, 0).single()
}

/// Whether the working tree has uncommitted changes. `None` when the check
/// could not be performed.
pub(crate) fn is_dirty(repo_dir: &Path) -> Option<bool> {
    git_stdout(repo_dir, &["status", "--porcelain"]).map(|stdout| !stdout.trim().is_empty())
}

/// Whether the repository has at least one remote configured.
pub(crate) fn has_remote(repo_dir: &Path) -> Option<bool> {
    git_stdout(repo_dir, &["remote"]).map(|stdout| !stdout.trim().is_empty())
}

/// Number of commits on local branches that are not reachable from any remote
/// ref, i.e. work that only exists on this machine.
pub(crate) fn unpushed_commit_count(repo_dir: &Path) -> Option<usize> {
    let stdout = git_stdout(
        repo_dir,
        &["log", "--branches", "--not", "--remotes", "--format=%H"],
    )?;
    Some(
        stdout
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
    )
}

/// Snapshot of a repository's working tree and branch sync state obtained from
/// a single `git status --porcelain=v2 --branch` invocation plus reflog stash count.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GitRepoStatus {
    pub(crate) branch: Option<String>,
    pub(crate) has_upstream: bool,
    pub(crate) ahead: usize,
    pub(crate) behind: usize,
    pub(crate) staged: usize,
    pub(crate) unstaged: usize,
    pub(crate) untracked: usize,
    pub(crate) stashes: usize,
}

impl GitRepoStatus {
    pub(crate) fn is_dirty(&self) -> bool {
        self.staged > 0 || self.unstaged > 0 || self.untracked > 0
    }
}

/// Inspect branch, ahead/behind, dirty counts, and stash count for `repo_dir`.
pub(crate) fn repo_status(repo_dir: &Path) -> Option<GitRepoStatus> {
    let stdout = git_stdout(repo_dir, &["status", "--porcelain=v2", "--branch"])?;
    let mut status = parse_status_porcelain_v2(&stdout);
    status.stashes = stash_count(repo_dir);
    Some(status)
}

fn parse_status_porcelain_v2(output: &str) -> GitRepoStatus {
    let mut status = GitRepoStatus::default();

    for line in output.lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            if head != "(detached)" {
                status.branch = Some(head.to_string());
            }
        } else if line.starts_with("# branch.upstream ") {
            status.has_upstream = true;
        } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
            let mut parts = ab.split_whitespace();
            if let Some(ahead) = parts.next().and_then(|s| s.strip_prefix('+')) {
                status.ahead = ahead.parse().unwrap_or(0);
            }
            if let Some(behind) = parts.next().and_then(|s| s.strip_prefix('-')) {
                status.behind = behind.parse().unwrap_or(0);
            }
        } else if line.starts_with("1 ") || line.starts_with("2 ") {
            if let Some(xy) = line.split_whitespace().nth(1) {
                let mut chars = xy.chars();
                if chars.next().is_some_and(|x| x != '.') {
                    status.staged += 1;
                }
                if chars.next().is_some_and(|y| y != '.') {
                    status.unstaged += 1;
                }
            }
        } else if line.starts_with("u ") {
            status.staged += 1;
            status.unstaged += 1;
        } else if line.starts_with("? ") {
            status.untracked += 1;
        }
    }

    status
}

/// Count git stash entries without spawning a git subprocess by reading the
/// stash reflog directly.
fn stash_count(repo_dir: &Path) -> usize {
    let Some(git_dir) = git_dir(repo_dir) else {
        return 0;
    };
    let stash_log = git_dir.join("logs").join("refs").join("stash");
    match fs::read_to_string(stash_log) {
        Ok(content) => content.lines().filter(|l| !l.trim().is_empty()).count(),
        Err(_) => 0,
    }
}

/// Best-effort recursive size of a directory in bytes. Symlinks are not
/// followed and unreadable entries are skipped.
pub(crate) fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };

    let mut total = 0;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            total += dir_size(&entry.path());
        } else if let Ok(metadata) = entry.metadata() {
            total += metadata.len();
        }
    }
    total
}

fn max_opt<T: Ord>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

fn git_stdout(repo_dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(args)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLONE_ENTRY: &str = "0000000000000000000000000000000000000000 abc123 Zhan Ba <c5e1856@gmail.com> 1690000000 +0800\tclone: from git@github.com:zhanba/pji.git";

    #[test]
    fn parses_timestamp_from_reflog_entry() {
        let at = parse_reflog_timestamp(CLONE_ENTRY).unwrap();

        assert_eq!(at.timestamp(), 1690000000);
    }

    #[test]
    fn parses_timestamp_when_author_name_has_spaces() {
        let line = "abc def Ada Lovelace Smith <ada@example.com> 1700000000 -0500\tcommit: hello";

        assert_eq!(
            parse_reflog_timestamp(line).unwrap().timestamp(),
            1700000000
        );
    }

    #[test]
    fn counts_entries_and_keeps_the_newest_timestamp() {
        let content = format!(
            "{CLONE_ENTRY}\nabc123 def456 Zhan Ba <c5e1856@gmail.com> 1700000000 +0800\tcheckout: moving from main to dev\n"
        );

        let (ops, last) = parse_reflog(&content);

        assert_eq!(ops, 2);
        assert_eq!(last.unwrap().timestamp(), 1700000000);
    }

    #[test]
    fn ignores_blank_lines() {
        let content = format!("{CLONE_ENTRY}\n\n");

        assert_eq!(parse_reflog(&content).0, 1);
    }

    #[test]
    fn a_single_reflog_entry_means_clone_only() {
        let activity = LocalActivity {
            ops: 1,
            ..Default::default()
        };

        assert!(activity.is_clone_only());
    }

    #[test]
    fn a_missing_reflog_is_not_reported_as_clone_only() {
        // 0 entries means the reflog is absent or disabled: usage is unknown,
        // which is not the same as "never used".
        let activity = LocalActivity::default();

        assert!(!activity.is_clone_only());
    }

    #[test]
    fn last_activity_takes_the_most_recent_signal() {
        let older = Utc.timestamp_opt(1_690_000_000, 0).unwrap();
        let newer = Utc.timestamp_opt(1_700_000_000, 0).unwrap();

        let activity = LocalActivity {
            head_touched_at: Some(older),
            ops: 3,
            last_op_at: Some(newer),
        };

        assert_eq!(activity.last_activity(), Some(newer));
    }

    #[test]
    fn last_activity_is_none_without_any_signal() {
        assert_eq!(LocalActivity::default().last_activity(), None);
    }

    #[test]
    fn resolves_relative_gitdir_pointer() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pji-activity-gitdir-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".git"), "gitdir: ../repo/.git/worktrees/wt1\n").unwrap();

        assert_eq!(git_dir(&dir), Some(dir.join("../repo/.git/worktrees/wt1")));

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_status_porcelain_v2_branch_and_changes() {
        let output = "\
# branch.oid abcdef
# branch.head main
# branch.upstream origin/main
# branch.ab +2 -1
1 M. N... 100644 100644 100644 aaa bbb src/a.rs
1 .M N... 100644 100644 100644 aaa bbb src/b.rs
2 RM N... 100644 100644 100644 aaa bbb R100 src/c.rs\tsrc/old.rs
? untracked.txt
";
        let status = parse_status_porcelain_v2(output);

        assert_eq!(status.branch.as_deref(), Some("main"));
        assert!(status.has_upstream);
        assert_eq!(status.ahead, 2);
        assert_eq!(status.behind, 1);
        assert_eq!(status.staged, 2);
        assert_eq!(status.unstaged, 2);
        assert_eq!(status.untracked, 1);
        assert!(status.is_dirty());
    }

    #[test]
    fn parses_detached_clean_status_porcelain_v2() {
        let output = "# branch.oid abcdef\n# branch.head (detached)\n";
        let status = parse_status_porcelain_v2(output);

        assert_eq!(status.branch, None);
        assert!(!status.has_upstream);
        assert!(!status.is_dirty());
    }
}
