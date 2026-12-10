use crate::{
    activity,
    config::{PjiConfig, PjiMetadata},
    constant::DEFAULT_STALE_IDLE_DAYS,
    error::PjiError,
    repo::{GitProtocol, GitURI, PjiRepo},
    util::{
        expand_git_shorthand, list_dir, parse_git_url, prune_empty_parent_dirs,
        try_get_repo_from_dir,
    },
    worktree::{
        self, add_worktree, copy_worktree_includes, delete_branch, get_default_worktree_path,
        get_main_repo_from_worktree, is_linked_worktree, list_local_branches, list_remote_branches,
        list_worktrees, prune_worktrees, remove_worktree,
    },
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Protocol {
    #[serde(rename = "SSH", alias = "Ssh")]
    Ssh,
    #[serde(rename = "HTTP", alias = "Https")]
    Https,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitUrl {
    pub hostname: String,
    pub owner: String,
    pub name: String,
    pub protocol: Protocol,
    pub original: String,
}

impl GitUrl {
    pub fn parse(url: &str) -> Result<Self, PjiError> {
        parse_git_url(url)
            .map(Self::from)
            .ok_or_else(|| PjiError::InvalidGitUrl(url.to_string()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repository {
    pub git: GitUrl,
    pub dir: PathBuf,
    pub root: PathBuf,
    pub created_at: DateTime<Utc>,
    pub last_opened_at: DateTime<Utc>,
    /// How often the repository was opened through pji.
    pub open_count: u64,
}

impl Repository {
    pub fn home_url(&self) -> Option<String> {
        match self.git.hostname.as_str() {
            "github.com" => Some(format!(
                "https://github.com/{}/{}",
                self.git.owner, self.git.name
            )),
            _ => None,
        }
    }

    pub fn issue_url(&self, issue: Option<u32>) -> Option<String> {
        match self.git.hostname.as_str() {
            "github.com" => match issue {
                Some(issue) => Some(format!(
                    "https://github.com/{}/{}/issues/{}",
                    self.git.owner, self.git.name, issue
                )),
                None => Some(format!(
                    "https://github.com/{}/{}/issues",
                    self.git.owner, self.git.name
                )),
            },
            _ => None,
        }
    }

    pub fn pull_request_url(&self, pr: Option<u32>) -> Option<String> {
        match self.git.hostname.as_str() {
            "github.com" => match pr {
                Some(pr) => Some(format!(
                    "https://github.com/{}/{}/pull/{}",
                    self.git.owner, self.git.name, pr
                )),
                None => Some(format!(
                    "https://github.com/{}/{}/pulls",
                    self.git.owner, self.git.name
                )),
            },
            _ => None,
        }
    }
}

/// Options for [`Pji::clone_repository_with_options`].
#[derive(Debug, Clone, Default)]
pub struct CloneOptions {
    /// Pass `--depth <N>` to `git clone` for shallow clones.
    pub depth: Option<u32>,
    /// Inherit stdin/stdout/stderr so `git clone` renders progress directly to the terminal.
    pub inherit_stdio: bool,
}

/// Options for [`Pji::status`].
#[derive(Debug, Clone, Default)]
pub struct StatusOptions {
    /// Restrict the scan to repositories under a specific root directory.
    pub root: Option<PathBuf>,
    /// Include clean repositories in [`StatusReport::entries`].
    pub include_clean: bool,
}

/// Health snapshot of a single registered repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoStatus {
    pub repo: Repository,
    pub missing: bool,
    pub branch: Option<String>,
    pub has_upstream: bool,
    pub ahead: usize,
    pub behind: usize,
    pub dirty: bool,
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub stashes: usize,
    pub linked_worktrees: usize,
    /// True when git status could not be read for an existing directory.
    pub unreadable: bool,
}

impl RepoStatus {
    /// True when this repository has uncommitted work, unsynced commits,
    /// stashes, linked worktrees, or cannot be read.
    pub fn needs_attention(&self) -> bool {
        self.missing
            || self.unreadable
            || self.dirty
            || self.ahead > 0
            || self.behind > 0
            || self.stashes > 0
            || self.linked_worktrees > 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusReport {
    pub entries: Vec<RepoStatus>,
    pub scanned: usize,
    pub attention_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanReport {
    pub added: Vec<Repository>,
    pub invalid_paths: Vec<PathBuf>,
    pub issues: Vec<ScanIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanIssue {
    pub path: PathBuf,
    pub message: String,
}

/// Filters for [`Pji::stale`].
#[derive(Debug, Clone)]
pub struct StaleOptions {
    /// Minimum number of idle days before a repository is reported.
    pub min_idle_days: i64,
    /// Maximum number of entries to return, applied after sorting.
    pub limit: Option<usize>,
    /// Measure on-disk size. This walks every file, so it is opt-in.
    pub with_size: bool,
}

impl Default for StaleOptions {
    fn default() -> Self {
        Self {
            min_idle_days: DEFAULT_STALE_IDLE_DAYS,
            limit: None,
            with_size: false,
        }
    }
}

/// A reason to keep a repository even though it looks unused.
///
/// Guards never remove an entry from the report; they annotate it, so that
/// deleting the repository is an informed decision rather than a surprise.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "kebab-case")]
pub enum StaleGuard {
    /// The working tree has uncommitted changes.
    Dirty,
    /// Commits exist locally that no remote has.
    Unpushed(usize),
    /// No remote is configured, so the local copy is the only copy.
    NoRemote,
    /// Linked worktrees still point at this repository.
    LinkedWorktrees(usize),
    /// A safety check could not be completed; treat the repository as unsafe.
    Unknown(String),
}

impl StaleGuard {
    /// Short human-readable form used in table output.
    pub fn label(&self) -> String {
        match self {
            Self::Dirty => "dirty".to_string(),
            Self::Unpushed(count) => format!("{count} unpushed"),
            Self::NoRemote => "no-remote".to_string(),
            Self::LinkedWorktrees(1) => "1 worktree".to_string(),
            Self::LinkedWorktrees(count) => format!("{count} worktrees"),
            Self::Unknown(check) => format!("{check}?"),
        }
    }
}

/// One repository that has shown no activity for at least the configured period.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StaleEntry {
    pub repo: Repository,
    /// Most recent activity found across all signals, if any was found.
    pub last_activity: Option<DateTime<Utc>>,
    /// Days since `last_activity`. `None` when no signal could be read at all.
    pub idle_days: Option<i64>,
    /// Number of HEAD reflog entries, i.e. how much the repository was used.
    pub ops: usize,
    /// The reflog holds only the initial clone: the repository was never worked in.
    pub clone_only: bool,
    pub size_bytes: Option<u64>,
    pub guards: Vec<StaleGuard>,
}

impl StaleEntry {
    /// True when no guard objected, meaning nothing would be lost by deleting
    /// the local copy.
    pub fn is_safe_to_remove(&self) -> bool {
        self.guards.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StaleReport {
    /// Stale repositories, clone-only first, then longest idle first.
    pub entries: Vec<StaleEntry>,
    /// Repositories registered in pji whose directory no longer exists.
    pub missing: Vec<Repository>,
    /// How many registered repositories were examined.
    pub scanned: usize,
}

#[derive(Debug, Clone)]
pub struct AddWorktreeRequest {
    pub repo_dir: PathBuf,
    pub branch: String,
    pub path: Option<PathBuf>,
    pub create_branch: bool,
    pub base_branch: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RemoveWorktreeRequest {
    pub repo_dir: PathBuf,
    pub worktree_path: PathBuf,
    pub force: bool,
}

pub type Worktree = worktree::GitWorktree;
pub type WorktreeList = worktree::WorktreeList;

#[derive(Debug, Clone)]
pub struct Pji {
    config: PjiConfig,
    metadata: PjiMetadata,
}

impl Pji {
    pub fn load() -> Result<Self, PjiError> {
        let config = PjiConfig::try_load().map_err(PjiError::Config)?;
        let metadata = PjiMetadata::try_load().map_err(PjiError::Metadata)?;
        Ok(Self { config, metadata })
    }

    pub fn config_file_path() -> Result<PathBuf, PjiError> {
        PjiConfig::get_config_file_path().map_err(PjiError::Config)
    }

    pub fn metadata_file_path() -> Result<PathBuf, PjiError> {
        PjiMetadata::get_metadata_file_path().map_err(PjiError::Metadata)
    }

    pub fn default_root() -> Result<PathBuf, PjiError> {
        PjiConfig::get_default_root()
    }

    pub fn save(&self) -> Result<(), PjiError> {
        self.config.save().map_err(PjiError::Config)?;
        self.metadata.try_save().map_err(PjiError::Metadata)
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.config.roots
    }

    pub fn add_root(&mut self, root: impl Into<PathBuf>) {
        let root = root.into();
        if !self.config.roots.contains(&root) {
            self.config.roots.push(root);
        }
    }

    pub fn remove_root(&mut self, root: impl AsRef<Path>) -> bool {
        let root = root.as_ref();
        let before = self.config.roots.len();
        self.config.roots.retain(|existing| existing != root);
        self.config.roots.len() != before
    }

    pub fn default_host(&self) -> &str {
        self.config.default_host()
    }

    pub fn set_default_host(&mut self, host: Option<String>) {
        self.config.default_host = host
            .map(|h| h.trim().trim_end_matches('/').to_string())
            .filter(|h| !h.is_empty());
    }

    pub fn default_protocol(&self) -> Protocol {
        Protocol::from(self.config.default_protocol())
    }

    pub fn set_default_protocol(&mut self, protocol: Option<Protocol>) {
        self.config.default_protocol = protocol.map(GitProtocol::from);
    }

    /// Expand a repository shorthand like `owner/repo` into a full Git URL
    /// using the configured `default_host` and `default_protocol`. Full URLs
    /// are returned unchanged.
    pub fn expand_git_url(&self, input: &str) -> String {
        expand_git_shorthand(
            input,
            self.config.default_host(),
            &self.config.default_protocol(),
        )
    }

    pub fn repositories(&self) -> Vec<Repository> {
        self.metadata
            .repos
            .iter()
            .cloned()
            .map(Repository::from)
            .collect()
    }

    pub fn repositories_by_last_opened(&self) -> Vec<Repository> {
        let mut repos = self.repositories();
        repos.sort_by_key(|repo| std::cmp::Reverse(repo.last_opened_at));
        repos
    }

    /// Repositories ordered by frecency: often-opened repositories rank high,
    /// but only while they are also recent.
    pub fn repositories_by_frecency(&self) -> Vec<Repository> {
        self.repositories_by_frecency_at(Utc::now())
    }

    fn repositories_by_frecency_at(&self, now: DateTime<Utc>) -> Vec<Repository> {
        let mut repos = self.repositories();
        repos.sort_by(|a, b| {
            frecency(b, now)
                .total_cmp(&frecency(a, now))
                .then(b.last_opened_at.cmp(&a.last_opened_at))
        });
        repos
    }

    pub fn parse_git_url(url: &str) -> Result<GitUrl, PjiError> {
        GitUrl::parse(url)
    }

    pub fn repository_path(root: impl AsRef<Path>, git: &GitUrl) -> PathBuf {
        let mut path = root.as_ref().join(&git.hostname);
        for segment in git.owner.split('/') {
            path.push(segment);
        }
        path.push(&git.name);
        path
    }

    /// Remove empty parent directories between `dir` and `root` (exclusive).
    ///
    /// Useful after removing a repository so empty owner/group (including
    /// nested GitLab subgroups) and hostname directories under `root` are
    /// cleaned up without ever removing `root` itself.
    pub fn prune_empty_parent_dirs(dir: impl AsRef<Path>, root: impl AsRef<Path>) -> Vec<PathBuf> {
        prune_empty_parent_dirs(dir.as_ref(), root.as_ref())
    }

    pub fn is_repository_registered(
        &self,
        url: &str,
        root: impl AsRef<Path>,
    ) -> Result<bool, PjiError> {
        let repo = PjiRepo::try_new(url, root.as_ref())?;
        Ok(self.metadata.has_repo(&repo))
    }

    pub fn unregister_repository(
        &mut self,
        url: &str,
        root: impl AsRef<Path>,
    ) -> Result<(), PjiError> {
        let repo = PjiRepo::try_new(url, root.as_ref())?;
        if !self.metadata.has_repo(&repo) {
            return Err(PjiError::RepositoryNotRegistered(repo.dir));
        }

        self.metadata.remove_repo(&repo);
        Ok(())
    }

    pub fn clone_repository(
        &mut self,
        url: &str,
        root: impl AsRef<Path>,
    ) -> Result<Repository, PjiError> {
        self.clone_repository_with_options(url, root, &CloneOptions::default())
    }

    pub fn clone_repository_with_options(
        &mut self,
        url: &str,
        root: impl AsRef<Path>,
        options: &CloneOptions,
    ) -> Result<Repository, PjiError> {
        let repo = PjiRepo::try_new(url, root.as_ref())?;
        if self.metadata.has_repo(&repo) {
            return Err(PjiError::RepositoryAlreadyRegistered(repo.dir));
        }

        if let Some(parent) = repo.dir.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let mut cmd = Command::new("git");
        cmd.arg("clone");
        if let Some(depth) = options.depth {
            cmd.arg("--depth").arg(depth.to_string());
        }
        cmd.arg(&repo.git_uri.uri).arg(&repo.dir);

        let command_str = format!("git clone {} {}", repo.git_uri.uri, repo.dir.display());
        let clone_result = if options.inherit_stdio {
            cmd.status().map_err(PjiError::from).and_then(|status| {
                if status.success() {
                    Ok(())
                } else {
                    Err(PjiError::GitCommand {
                        command: command_str,
                        stderr: format!("exit status {status}"),
                    })
                }
            })
        } else {
            cmd.output().map_err(PjiError::from).and_then(|output| {
                if output.status.success() {
                    Ok(())
                } else {
                    Err(PjiError::GitCommand {
                        command: command_str,
                        stderr: command_error_output(&output),
                    })
                }
            })
        };

        if let Err(err) = clone_result {
            Self::prune_empty_parent_dirs(&repo.dir, root.as_ref());
            return Err(err);
        }

        self.metadata.add_repo(&repo);
        Ok(repo.into())
    }

    pub fn find_repositories(&self, query: &str) -> Vec<Repository> {
        let query = query.to_lowercase();
        self.repositories()
            .into_iter()
            .filter(|repo| {
                query.is_empty()
                    || repo.git.owner.to_lowercase().contains(&query)
                    || repo.git.name.to_lowercase().contains(&query)
                    || repo.git.original.to_lowercase().contains(&query)
                    || repo.dir.to_string_lossy().to_lowercase().contains(&query)
            })
            .collect()
    }

    pub fn scan(&mut self) -> Result<ScanReport, PjiError> {
        self.metadata.deduplicate();

        let mut added = Vec::new();
        let mut invalid_paths = Vec::new();
        let mut issues = Vec::new();
        for root in self.config.roots.clone() {
            let scan = scan_root(&root)?;
            invalid_paths.extend(scan.invalid_paths);
            issues.extend(scan.issues);

            for repo in scan.added {
                let pji_repo = PjiRepo::from(repo.clone());
                if !self.metadata.has_repo(&pji_repo) {
                    self.metadata.repos.push(pji_repo);
                    added.push(repo);
                }
            }
        }

        Ok(ScanReport {
            added,
            invalid_paths,
            issues,
        })
    }

    /// Report repositories that show no sign of activity.
    ///
    /// Activity is read from git itself (`.git/HEAD` mtime, the HEAD reflog and
    /// the last commit) rather than from pji's own counters, so the result is
    /// retroactive and also covers repositories entered without pji.
    ///
    /// Probing is staged for speed: every repository gets the cheap
    /// filesystem-only check, and only those that already look idle pay for
    /// the `git` subprocesses behind the last-commit lookup and the safety
    /// guards.
    pub fn stale(&self, options: &StaleOptions) -> StaleReport {
        self.stale_at(options, Utc::now())
    }

    fn stale_at(&self, options: &StaleOptions, now: DateTime<Utc>) -> StaleReport {
        let repos = self.repositories();
        let scanned = repos.len();
        let mut missing = Vec::new();
        let mut idle_candidates = Vec::new();

        // Stage 1: pure filesystem probe across every registered repository.
        for repo in repos {
            if !repo.dir.exists() {
                missing.push(repo);
                continue;
            }

            let local = activity::local_activity(&repo.dir);
            if is_recently_active(local.last_activity(), now, options.min_idle_days) {
                continue;
            }

            idle_candidates.push((repo, local));
        }

        // Stage 2: consult git's last commit in parallel to drop false positives
        // before sorting and applying `--limit`.
        let last_commits = parallel_map(&idle_candidates, |(repo, _)| {
            activity::last_commit_at(&repo.dir)
        });

        let mut candidates = Vec::new();
        for ((repo, local), commit_at) in idle_candidates.into_iter().zip(last_commits) {
            let last_activity = later_of(local.last_activity(), commit_at);
            if is_recently_active(last_activity, now, options.min_idle_days) {
                continue;
            }

            let days = idle_days(last_activity, now);
            let clone_only = local.is_clone_only();
            candidates.push(StaleCandidate {
                repo,
                ops: local.ops,
                clone_only,
                last_activity,
                idle_days: days,
            });
        }

        candidates.sort_by(|a, b| {
            b.clone_only
                .cmp(&a.clone_only)
                .then(b.rank().cmp(&a.rank()))
                .then_with(|| a.repo.dir.cmp(&b.repo.dir))
        });
        if let Some(limit) = options.limit {
            candidates.truncate(limit);
        }

        // Stage 3: run safety guards and optional disk size walk in parallel,
        // and only for the entries that survived `--limit`.
        let details = parallel_map(&candidates, |candidate| {
            let guards = collect_guards(&candidate.repo.dir, candidate.last_activity.is_some());
            let size_bytes = options
                .with_size
                .then(|| activity::dir_size(&candidate.repo.dir));
            (guards, size_bytes)
        });

        let entries = candidates
            .into_iter()
            .zip(details)
            .map(|(candidate, (guards, size_bytes))| StaleEntry {
                repo: candidate.repo,
                last_activity: candidate.last_activity,
                idle_days: candidate.idle_days,
                ops: candidate.ops,
                clone_only: candidate.clone_only,
                size_bytes,
                guards,
            })
            .collect();

        StaleReport {
            entries,
            missing,
            scanned,
        }
    }

    /// Inspect working tree health across all registered repositories in parallel.
    pub fn status(&self, options: &StatusOptions) -> StatusReport {
        let mut repos = self.repositories_by_last_opened();
        if let Some(root) = &options.root {
            repos.retain(|repo| &repo.root == root);
        }
        let scanned = repos.len();

        let statuses = parallel_map(&repos, |repo| inspect_repo_status(repo.clone()));
        let attention_count = statuses
            .iter()
            .filter(|entry| entry.needs_attention())
            .count();

        let entries = if options.include_clean {
            statuses
        } else {
            statuses
                .into_iter()
                .filter(RepoStatus::needs_attention)
                .collect()
        };

        StatusReport {
            entries,
            scanned,
            attention_count,
        }
    }

    pub fn resolve_repository(&self, cwd: impl AsRef<Path>) -> Option<Repository> {
        let cwd = cwd.as_ref();
        let resolved_dir = resolve_git_dir(cwd).unwrap_or_else(|| cwd.to_path_buf());

        self.metadata
            .repos
            .iter()
            .find(|repo| resolved_dir.starts_with(&repo.dir))
            .cloned()
            .map(Repository::from)
    }

    pub fn resolve_git_dir(cwd: impl AsRef<Path>) -> Option<PathBuf> {
        resolve_git_dir(cwd.as_ref())
    }

    /// Record that the repository at `dir` was opened.
    ///
    /// Returns `false` when `dir` is not a registered repository. Callers still
    /// have to [`Pji::save`] to persist the change.
    pub fn record_open(&mut self, dir: impl AsRef<Path>) -> bool {
        let Some(repo) = self
            .metadata
            .repos
            .iter_mut()
            .find(|repo| repo.dir == dir.as_ref())
        else {
            return false;
        };

        repo.record_open();
        true
    }

    pub fn list_worktrees(&self, repo_dir: impl AsRef<Path>) -> Result<WorktreeList, PjiError> {
        list_worktrees(&repo_dir.as_ref().to_path_buf())?.ok_or_else(|| {
            PjiError::InvalidWorktree(format!(
                "no worktrees found for {}",
                repo_dir.as_ref().display()
            ))
        })
    }

    pub fn default_worktree_path(repo_dir: impl AsRef<Path>, branch: &str) -> PathBuf {
        get_default_worktree_path(repo_dir.as_ref(), branch)
    }

    pub fn add_worktree(&self, request: AddWorktreeRequest) -> Result<PathBuf, PjiError> {
        add_worktree(
            &request.repo_dir,
            &request.branch,
            request.path,
            request.create_branch,
            request.base_branch.as_deref(),
        )
        .map_err(|stderr| PjiError::GitCommand {
            command: format!(
                "git -C {} worktree add {}",
                request.repo_dir.display(),
                request.branch
            ),
            stderr,
        })
    }

    pub fn remove_worktree(&self, request: RemoveWorktreeRequest) -> Result<(), PjiError> {
        remove_worktree(&request.repo_dir, &request.worktree_path, request.force).map_err(
            |stderr| PjiError::GitCommand {
                command: format!(
                    "git -C {} worktree remove {}",
                    request.repo_dir.display(),
                    request.worktree_path.display()
                ),
                stderr,
            },
        )
    }

    pub fn copy_worktree_includes(
        &self,
        repo_dir: impl AsRef<Path>,
        worktree_path: impl AsRef<Path>,
    ) -> Result<Vec<PathBuf>, PjiError> {
        copy_worktree_includes(repo_dir.as_ref(), worktree_path.as_ref())
    }

    pub fn delete_branch(
        &self,
        repo_dir: impl AsRef<Path>,
        branch: &str,
        force: bool,
    ) -> Result<(), PjiError> {
        delete_branch(repo_dir.as_ref(), branch, force).map_err(|stderr| PjiError::GitCommand {
            command: format!(
                "git -C {} branch {} {}",
                repo_dir.as_ref().display(),
                if force { "-D" } else { "-d" },
                branch
            ),
            stderr,
        })
    }

    pub fn prune_worktrees(&self, repo_dir: impl AsRef<Path>) -> Result<String, PjiError> {
        prune_worktrees(&repo_dir.as_ref().to_path_buf()).map_err(|stderr| PjiError::GitCommand {
            command: format!("git -C {} worktree prune -v", repo_dir.as_ref().display()),
            stderr,
        })
    }

    pub fn local_branches(&self, repo_dir: impl AsRef<Path>) -> Vec<String> {
        list_local_branches(&repo_dir.as_ref().to_path_buf())
    }

    pub fn remote_branches(&self, repo_dir: impl AsRef<Path>) -> Vec<String> {
        list_remote_branches(&repo_dir.as_ref().to_path_buf())
    }
}

fn inspect_repo_status(repo: Repository) -> RepoStatus {
    if !repo.dir.exists() {
        return RepoStatus {
            repo,
            missing: true,
            branch: None,
            has_upstream: false,
            ahead: 0,
            behind: 0,
            dirty: false,
            staged: 0,
            unstaged: 0,
            untracked: 0,
            stashes: 0,
            linked_worktrees: 0,
            unreadable: false,
        };
    }

    let linked_worktrees = if worktree::may_have_linked_worktrees(&repo.dir) {
        list_worktrees(&repo.dir)
            .ok()
            .flatten()
            .map(|wts| wts.linked.len())
            .unwrap_or(0)
    } else {
        0
    };

    match activity::repo_status(&repo.dir) {
        Some(git_status) => RepoStatus {
            dirty: git_status.is_dirty(),
            branch: git_status.branch,
            has_upstream: git_status.has_upstream,
            ahead: git_status.ahead,
            behind: git_status.behind,
            staged: git_status.staged,
            unstaged: git_status.unstaged,
            untracked: git_status.untracked,
            stashes: git_status.stashes,
            linked_worktrees,
            missing: false,
            unreadable: false,
            repo,
        },
        None => RepoStatus {
            repo,
            missing: false,
            branch: None,
            has_upstream: false,
            ahead: 0,
            behind: 0,
            dirty: false,
            staged: 0,
            unstaged: 0,
            untracked: 0,
            stashes: 0,
            linked_worktrees,
            unreadable: true,
        },
    }
}

fn scan_root(root: &Path) -> Result<ScanReport, PjiError> {
    if !root.is_dir() {
        return Ok(ScanReport {
            added: Vec::new(),
            invalid_paths: Vec::new(),
            issues: Vec::new(),
        });
    }

    let mut added = Vec::new();
    let mut invalid_paths = Vec::new();
    let mut issues = Vec::new();

    for hostname_dir in list_dir(&root.to_path_buf())? {
        for owner_dir in list_dir(&hostname_dir)? {
            scan_namespace_dir(
                root,
                &owner_dir,
                0,
                &mut added,
                &mut invalid_paths,
                &mut issues,
            )?;
        }
    }

    Ok(ScanReport {
        added,
        invalid_paths,
        issues,
    })
}

/// Descend through owner/subgroup directories under a hostname directory until
/// hitting git repositories. This handles both standard `owner/repo` layouts
/// and nested GitLab subgroups (`org/team/repo`) while skipping worktrees.
fn scan_namespace_dir(
    root: &Path,
    namespace_dir: &Path,
    depth: usize,
    added: &mut Vec<Repository>,
    invalid_paths: &mut Vec<PathBuf>,
    issues: &mut Vec<ScanIssue>,
) -> Result<(), PjiError> {
    const MAX_SUBGROUP_DEPTH: usize = 5;

    for candidate in list_dir(&namespace_dir.to_path_buf())? {
        if is_linked_worktree(&candidate) || is_worktree_dir(&candidate) {
            continue;
        }

        if candidate.join(".git").is_dir() {
            register_scanned_repo(root, candidate, added, invalid_paths, issues)?;
            continue;
        }

        let children = list_dir(&candidate)?;
        if !children.is_empty() && depth < MAX_SUBGROUP_DEPTH {
            scan_namespace_dir(root, &candidate, depth + 1, added, invalid_paths, issues)?;
        } else {
            register_scanned_repo(root, candidate, added, invalid_paths, issues)?;
        }
    }

    Ok(())
}

fn register_scanned_repo(
    root: &Path,
    repo_dir: PathBuf,
    added: &mut Vec<Repository>,
    invalid_paths: &mut Vec<PathBuf>,
    issues: &mut Vec<ScanIssue>,
) -> Result<(), PjiError> {
    let repo_url = match try_get_repo_from_dir(&repo_dir) {
        Ok(Some(repo_url)) => repo_url,
        Ok(None) => {
            invalid_paths.push(repo_dir.clone());
            issues.push(ScanIssue {
                path: repo_dir,
                message: "remote.origin.url not found".to_string(),
            });
            return Ok(());
        }
        Err(PjiError::Io(err)) => return Err(PjiError::Io(err)),
        Err(err) => {
            invalid_paths.push(repo_dir.clone());
            issues.push(ScanIssue {
                path: repo_dir,
                message: err.to_string(),
            });
            return Ok(());
        }
    };

    let repo = match PjiRepo::try_new(&repo_url, root) {
        Ok(repo) => repo,
        Err(err) => {
            invalid_paths.push(repo_dir.clone());
            issues.push(ScanIssue {
                path: repo_dir,
                message: err.to_string(),
            });
            return Ok(());
        }
    };
    if repo.dir == repo_dir {
        added.push(repo.into());
    } else {
        invalid_paths.push(repo_dir.clone());
        issues.push(ScanIssue {
            path: repo_dir,
            message: "repository remote does not match pji directory layout".to_string(),
        });
    }
    Ok(())
}

/// Rank a repository by how often *and* how recently it was opened.
///
/// Recency is applied as a bucketed multiplier rather than a continuous decay:
/// it needs no extra stored state beyond the two fields that already exist, and
/// at the scale of a personal repository list the buckets are indistinguishable
/// from a smooth curve.
fn frecency(repo: &Repository, now: DateTime<Utc>) -> f64 {
    const HOUR: i64 = 1;
    const DAY: i64 = 24 * HOUR;
    const WEEK: i64 = 7 * DAY;

    let hours = (now - repo.last_opened_at).num_hours();
    let recency = match hours {
        ..HOUR => 4.0,
        HOUR..DAY => 2.0,
        DAY..WEEK => 0.5,
        _ => 0.25,
    };

    // Repositories registered before pji counted opens have a count of zero;
    // treating them as opened once keeps recency meaningful for them.
    repo.open_count.max(1) as f64 * recency
}

/// Whether the repository is known to have been touched within the idle window.
///
/// Missing signals count as *not* recently active: a repository we cannot read
/// belongs in the report, where its guards will say why it could not be judged.
fn is_recently_active(
    last_activity: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    min_idle_days: i64,
) -> bool {
    idle_days(last_activity, now).is_some_and(|idle| idle < min_idle_days)
}

fn idle_days(last_activity: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<i64> {
    last_activity.map(|at| (now - at).num_days().max(0))
}

fn later_of(a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

struct StaleCandidate {
    repo: Repository,
    ops: usize,
    clone_only: bool,
    last_activity: Option<DateTime<Utc>>,
    idle_days: Option<i64>,
}

impl StaleCandidate {
    /// Sort key: longest idle first, with unreadable repositories at the very top
    /// since they need attention the most.
    fn rank(&self) -> i64 {
        self.idle_days.unwrap_or(i64::MAX)
    }
}

/// Map `items` in parallel with a bounded worker pool while preserving order.
fn parallel_map<T, R, F>(items: &[T], f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    if items.len() <= 1 {
        return items.iter().map(f).collect();
    }

    let workers = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(items.len());
    let next_index = AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<R>>> =
        (0..items.len()).map(|_| std::sync::Mutex::new(None)).collect();

    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let idx = next_index.fetch_add(1, Ordering::Relaxed);
                if idx >= items.len() {
                    break;
                }
                let value = f(&items[idx]);
                *results[idx].lock().unwrap() = Some(value);
            });
        }
    });

    results
        .into_iter()
        .map(|slot| slot.into_inner().unwrap().unwrap())
        .collect()
}

/// Run the safety checks that must pass before a repository can be deleted.
///
/// A check that cannot be completed yields [`StaleGuard::Unknown`] rather than
/// silently passing, so a failing `git` never makes a repository look safe.
fn collect_guards(repo_dir: &Path, has_activity_signal: bool) -> Vec<StaleGuard> {
    let mut guards = Vec::new();

    if !has_activity_signal {
        guards.push(StaleGuard::Unknown("activity".to_string()));
    }

    match activity::is_dirty(repo_dir) {
        Some(true) => guards.push(StaleGuard::Dirty),
        Some(false) => {}
        None => guards.push(StaleGuard::Unknown("dirty".to_string())),
    }

    match activity::has_remote(repo_dir) {
        // Without a remote every commit is unpushed, so the two checks would
        // report the same fact twice.
        Some(false) => guards.push(StaleGuard::NoRemote),
        Some(true) => match activity::unpushed_commit_count(repo_dir) {
            Some(0) => {}
            Some(count) => guards.push(StaleGuard::Unpushed(count)),
            None => guards.push(StaleGuard::Unknown("unpushed".to_string())),
        },
        None => guards.push(StaleGuard::Unknown("remote".to_string())),
    }

    if worktree::may_have_linked_worktrees(repo_dir) {
        match list_worktrees(&repo_dir.to_path_buf()) {
            Ok(Some(worktrees)) if worktrees.has_linked() => {
                guards.push(StaleGuard::LinkedWorktrees(worktrees.linked.len()))
            }
            Ok(_) => {}
            Err(_) => guards.push(StaleGuard::Unknown("worktree".to_string())),
        }
    }

    guards
}

fn command_error_output(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        format!("exit status {}", output.status)
    } else {
        stderr
    }
}

fn is_worktree_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.ends_with(".worktree") || name.ends_with(".worktrees"))
        .unwrap_or(false)
}

fn resolve_git_dir(cwd: &Path) -> Option<PathBuf> {
    let mut check_dir = cwd.to_path_buf();
    loop {
        if is_linked_worktree(&check_dir) {
            return get_main_repo_from_worktree(&check_dir);
        }

        if check_dir.join(".git").is_dir() {
            return Some(check_dir);
        }

        if !check_dir.pop() {
            return None;
        }
    }
}

impl From<GitURI> for GitUrl {
    fn from(git_uri: GitURI) -> Self {
        Self {
            hostname: git_uri.hostname,
            owner: git_uri.user,
            name: git_uri.repo,
            protocol: Protocol::from(git_uri.protocol),
            original: git_uri.uri,
        }
    }
}

impl From<GitUrl> for GitURI {
    fn from(git: GitUrl) -> Self {
        Self {
            hostname: git.hostname,
            user: git.owner,
            repo: git.name,
            protocol: GitProtocol::from(git.protocol),
            uri: git.original,
        }
    }
}

impl From<GitProtocol> for Protocol {
    fn from(protocol: GitProtocol) -> Self {
        match protocol {
            GitProtocol::Ssh => Self::Ssh,
            GitProtocol::Https => Self::Https,
        }
    }
}

impl From<Protocol> for GitProtocol {
    fn from(protocol: Protocol) -> Self {
        match protocol {
            Protocol::Ssh => Self::Ssh,
            Protocol::Https => Self::Https,
        }
    }
}

impl From<PjiRepo> for Repository {
    fn from(repo: PjiRepo) -> Self {
        Self {
            git: repo.git_uri.into(),
            dir: repo.dir,
            root: repo.root,
            created_at: repo.create_time,
            last_opened_at: repo.last_open_time,
            open_count: repo.open_count,
        }
    }
}

impl From<Repository> for PjiRepo {
    fn from(repo: Repository) -> Self {
        Self {
            git_uri: repo.git.into(),
            dir: repo.dir,
            root: repo.root,
            create_time: repo.created_at,
            last_open_time: repo.last_opened_at,
            open_count: repo.open_count,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_git_url_for_public_api() {
        let git = Pji::parse_git_url("git@github.com:zhanba/pji.git").unwrap();

        assert_eq!(git.hostname, "github.com");
        assert_eq!(git.owner, "zhanba");
        assert_eq!(git.name, "pji");
        assert_eq!(git.protocol, Protocol::Ssh);
    }

    #[test]
    fn computes_repository_path() {
        let git = GitUrl::parse("https://github.com/zhanba/pji.git").unwrap();
        let path = Pji::repository_path("/tmp/pji", &git);

        assert_eq!(path, PathBuf::from("/tmp/pji/github.com/zhanba/pji"));
    }

    #[test]
    fn identifies_worktree_dirs_by_name() {
        assert!(is_worktree_dir(Path::new(
            "/tmp/pji/github.com/zhanba/pji.worktree"
        )));
        assert!(is_worktree_dir(Path::new(
            "/tmp/pji/github.com/zhanba/pji.worktrees"
        )));
        assert!(!is_worktree_dir(Path::new(
            "/tmp/pji/github.com/zhanba/pji"
        )));
        assert!(!is_worktree_dir(Path::new(
            "/tmp/pji/github.com/zhanba/worktree-tools"
        )));
    }

    fn at(days_ago: i64, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        Some(now - chrono::Duration::days(days_ago))
    }

    fn repository(open_count: u64, last_opened_at: DateTime<Utc>) -> Repository {
        Repository {
            git: GitUrl::parse("git@github.com:zhanba/pji.git").unwrap(),
            dir: PathBuf::from("/tmp/pji/github.com/zhanba/pji"),
            root: PathBuf::from("/tmp/pji"),
            created_at: last_opened_at,
            last_opened_at,
            open_count,
        }
    }

    #[test]
    fn frecency_prefers_the_more_used_repository_at_equal_recency() {
        let now = Utc::now();
        let last_opened_at = now - chrono::Duration::hours(3);

        assert!(
            frecency(&repository(10, last_opened_at), now)
                > frecency(&repository(2, last_opened_at), now)
        );
    }

    #[test]
    fn a_fresh_open_outranks_a_moderately_used_older_one() {
        let now = Utc::now();
        let fresh = repository(1, now - chrono::Duration::minutes(10));
        let older = repository(4, now - chrono::Duration::days(30));

        assert!(frecency(&fresh, now) > frecency(&older, now));
    }

    #[test]
    fn a_heavily_used_repository_survives_a_month_of_neglect() {
        // Recency scales the count instead of replacing it, so the project you
        // live in stays near the top of the finder even after a quiet month.
        let now = Utc::now();
        let favourite = repository(50, now - chrono::Duration::days(30));
        let fresh = repository(1, now - chrono::Duration::minutes(10));

        assert!(frecency(&favourite, now) > frecency(&fresh, now));
    }

    #[test]
    fn repositories_without_a_recorded_open_are_still_ranked_by_recency() {
        // Metadata written before open counting existed has count 0; those
        // repositories must not all collapse to the same score.
        let now = Utc::now();
        let recent = repository(0, now - chrono::Duration::hours(2));
        let old = repository(0, now - chrono::Duration::days(30));

        assert!(frecency(&recent, now) > frecency(&old, now));
    }

    #[test]
    fn idle_days_counts_whole_days_since_the_last_signal() {
        let now = Utc::now();

        assert_eq!(idle_days(at(90, now), now), Some(90));
        assert_eq!(idle_days(None, now), None);
    }

    #[test]
    fn a_clock_skewed_future_timestamp_reads_as_zero_idle_days() {
        let now = Utc::now();

        assert_eq!(idle_days(at(-5, now), now), Some(0));
    }

    #[test]
    fn later_of_prefers_the_newer_signal_and_tolerates_missing_ones() {
        let now = Utc::now();
        let older = at(100, now);
        let newer = at(10, now);

        assert_eq!(later_of(older, newer), newer);
        assert_eq!(later_of(newer, older), newer);
        assert_eq!(later_of(None, older), older);
        assert_eq!(later_of(None, None), None);
    }

    #[test]
    fn a_repository_without_any_signal_is_never_considered_active() {
        // Unreadable repositories must reach the report rather than be
        // silently treated as recently used.
        assert!(!is_recently_active(None, Utc::now(), 180));
    }

    #[test]
    fn activity_inside_the_idle_window_excludes_a_repository() {
        let now = Utc::now();

        assert!(is_recently_active(at(179, now), now, 180));
        assert!(!is_recently_active(at(180, now), now, 180));
    }

    #[test]
    fn guards_render_the_detail_that_makes_them_actionable() {
        assert_eq!(StaleGuard::Dirty.label(), "dirty");
        assert_eq!(StaleGuard::Unpushed(3).label(), "3 unpushed");
        assert_eq!(StaleGuard::NoRemote.label(), "no-remote");
        assert_eq!(StaleGuard::LinkedWorktrees(1).label(), "1 worktree");
        assert_eq!(StaleGuard::LinkedWorktrees(2).label(), "2 worktrees");
        assert_eq!(StaleGuard::Unknown("dirty".to_string()).label(), "dirty?");
    }

    #[test]
    fn github_urls_use_pulls_for_pr_list_and_pull_for_specific_pr() {
        let repo = repository(1, Utc::now());

        assert_eq!(
            repo.home_url().as_deref(),
            Some("https://github.com/zhanba/pji")
        );
        assert_eq!(
            repo.pull_request_url(None).as_deref(),
            Some("https://github.com/zhanba/pji/pulls")
        );
        assert_eq!(
            repo.pull_request_url(Some(42)).as_deref(),
            Some("https://github.com/zhanba/pji/pull/42")
        );
        assert_eq!(
            repo.issue_url(None).as_deref(),
            Some("https://github.com/zhanba/pji/issues")
        );
        assert_eq!(
            repo.issue_url(Some(7)).as_deref(),
            Some("https://github.com/zhanba/pji/issues/7")
        );
    }

    #[test]
    fn parallel_map_preserves_input_order() {
        let items: Vec<usize> = (0..32).collect();
        let doubled = parallel_map(&items, |x| x * 2);

        assert_eq!(doubled, items.into_iter().map(|x| x * 2).collect::<Vec<_>>());
    }

    #[test]
    fn public_prune_empty_parent_dirs_cleans_group_without_removing_root() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("pji-api-prune-{}-{nanos}", std::process::id()));
        let git = GitUrl::parse("git@gitlab.com:acme/platform/service.git").unwrap();
        let repo_dir = Pji::repository_path(&root, &git);
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::remove_dir_all(&repo_dir).unwrap();

        let removed = Pji::prune_empty_parent_dirs(&repo_dir, &root);

        assert_eq!(
            removed,
            vec![
                root.join("gitlab.com/acme/platform"),
                root.join("gitlab.com/acme"),
                root.join("gitlab.com"),
            ]
        );
        assert!(root.exists());
        assert!(!root.join("gitlab.com").exists());

        std::fs::remove_dir_all(&root).unwrap();
    }
}
