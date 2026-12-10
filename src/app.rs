use anyhow::{anyhow, Context, Result};
use arboard::Clipboard;
use clap::ValueEnum;
use comfy_table::Table;
use dialoguer::{
    console::{style, Key, Term},
    Confirm, FuzzySelect, MultiSelect, Select,
};
use pji::{
    AddWorktreeRequest, CloneOptions, Pji, PjiError, Protocol, RemoveWorktreeRequest, RepoStatus,
    Repository, StaleEntry, StaleOptions, StaleReport, StatusOptions, StatusReport, Worktree,
    WorktreeList,
};
use serde::Serialize;
use std::env;
use std::fs::{self, create_dir_all, remove_dir_all, remove_file};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::shell::PJI_CD_FILE_ENV;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ListSort {
    /// Most recently opened first (default)
    #[default]
    Recent,
    /// Frequency + recency score
    Frecency,
    /// Alphabetical by owner/repo
    Name,
    /// Most opened first
    Opens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ConfigProtocol {
    Ssh,
    Https,
}

impl From<ConfigProtocol> for Protocol {
    fn from(protocol: ConfigProtocol) -> Self {
        match protocol {
            ConfigProtocol::Ssh => Self::Ssh,
            ConfigProtocol::Https => Self::Https,
        }
    }
}

#[derive(Debug, Serialize)]
struct ConfigSummary {
    roots: Vec<PathBuf>,
    default_host: String,
    default_protocol: Protocol,
    config_file: Option<PathBuf>,
    metadata_file: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct ListEntryJson {
    #[serde(flatten)]
    repo: Repository,
    exists: bool,
    worktrees: usize,
}

#[derive(Debug, Serialize)]
struct WorktreeListJson {
    repo_dir: PathBuf,
    count: usize,
    main: Worktree,
    linked: Vec<Worktree>,
}

/// Runtime behavior selected by CLI flags and terminal detection.
pub struct AppOptions {
    /// Whether pji may prompt, fuzzy-select, copy to the clipboard, or open a shell.
    pub interactive: bool,
    /// Explicit root to use when a command cannot safely choose one.
    pub root: Option<PathBuf>,
}

impl Default for AppOptions {
    fn default() -> Self {
        Self {
            interactive: true,
            root: None,
        }
    }
}

pub struct PjiApp {
    pji: Pji,
    options: AppOptions,
}

impl PjiApp {
    pub fn new(options: AppOptions) -> Result<Self> {
        let pji = Pji::load().context("failed to load pji data")?;
        Ok(Self { pji, options })
    }

    pub fn start_config(&mut self, root: Option<PathBuf>) -> Result<()> {
        if let Some(root) = root {
            self.add_root_path(root)?;
        } else {
            self.add_root()?;
        }
        Ok(())
    }

    pub fn config_show(&self, json: bool) -> Result<()> {
        let summary = ConfigSummary {
            roots: self.pji.roots().to_vec(),
            default_host: self.pji.default_host().to_string(),
            default_protocol: self.pji.default_protocol(),
            config_file: Pji::config_file_path().ok(),
            metadata_file: Pji::metadata_file_path().ok(),
        };

        let mut out = io::stdout().lock();
        if json {
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&summary)
                    .context("failed to serialize pji config")?
            )?;
            return Ok(());
        }

        writeln!(out, "Roots:")?;
        if summary.roots.is_empty() {
            writeln!(out, "  (none)")?;
        } else {
            for root in &summary.roots {
                writeln!(out, "  - {}", root.display())?;
            }
        }
        let protocol = match summary.default_protocol {
            Protocol::Ssh => "ssh",
            Protocol::Https => "https",
        };
        writeln!(out, "Default host: {}", summary.default_host)?;
        writeln!(out, "Default protocol: {protocol}")?;
        if let Some(path) = &summary.config_file {
            writeln!(out, "Config file: {}", path.display())?;
        }
        if let Some(path) = &summary.metadata_file {
            writeln!(out, "Metadata file: {}", path.display())?;
        }
        Ok(())
    }

    pub fn config_remove_root(&mut self, root: PathBuf) -> Result<()> {
        if !self.pji.remove_root(&root) {
            Self::warn_message(&format!(
                "Root '{}' is not configured in pji.",
                root.display()
            ));
            return Ok(());
        }
        self.pji
            .save()
            .context("failed to save pji config after removing root")?;
        Self::success_message(&format!("Root '{}' removed from config.", root.display()));
        Ok(())
    }

    pub fn config_set(
        &mut self,
        default_host: Option<String>,
        default_protocol: Option<ConfigProtocol>,
    ) -> Result<()> {
        if default_host.is_none() && default_protocol.is_none() {
            return Err(anyhow!(
                "specify at least one setting (`--default-host` or `--default-protocol`)"
            ));
        }

        if let Some(host) = default_host {
            self.pji.set_default_host(Some(host));
        }
        if let Some(protocol) = default_protocol {
            self.pji.set_default_protocol(Some(protocol.into()));
        }

        self.pji
            .save()
            .context("failed to save pji config after updating defaults")?;
        Self::success_message("Configuration updated.");
        self.config_show(false)
    }

    fn add_root(&mut self) -> Result<Option<PathBuf>> {
        if !self.options.interactive {
            return Err(anyhow!(
                "root path is required in non-interactive mode; pass `pji -n config <ROOT>`"
            ));
        }

        let Some(name) = Self::input_text(
            "Enter the full path for the new pji root directory",
            Some(
                Pji::default_root()
                    .context("failed to determine default pji root")?
                    .display()
                    .to_string(),
            ),
        )?
        else {
            return Ok(None);
        };
        self.add_root_path(PathBuf::from(&name))
    }

    fn add_root_path(&mut self, path: PathBuf) -> Result<Option<PathBuf>> {
        if self.pji.roots().contains(&path) {
            Self::warn_message(&format!(
                "Root '{}' already exists. Please choose another.",
                path.display()
            ));
            return Ok(None);
        }

        if !path.exists() {
            println!("Creating directory '{}'...", path.display());
            create_dir_all(&path)
                .with_context(|| format!("failed to create directory '{}'", path.display()))?;
            Self::success_message(&format!("Directory '{}' created.", path.display()));
        }

        self.pji.add_root(path.clone());
        self.pji
            .save()
            .context("failed to save pji config after adding root")?;
        Self::success_message(&format!("Root '{}' added successfully.", path.display()));
        Ok(Some(path))
    }

    fn get_working_root(&mut self) -> Result<Option<PathBuf>> {
        if let Some(root) = &self.options.root {
            return Ok(Some(root.clone()));
        }

        match self.pji.roots().len() {
            0 => {
                if !self.options.interactive {
                    return Err(anyhow!(
                        "no pji roots found in non-interactive mode; pass `--root <DIR>` or run `pji config <ROOT>`"
                    ));
                }
                Self::warn_message("No pji roots found. Let's add one first.");
                self.add_root()
            }
            1 => Ok(Some(self.pji.roots()[0].clone())),
            _ => {
                if !self.options.interactive {
                    return Err(anyhow!(
                        "multiple pji roots found in non-interactive mode; pass `--root <DIR>`"
                    ));
                }
                let items = self
                    .pji
                    .roots()
                    .iter()
                    .map(|x| x.display().to_string())
                    .collect::<Vec<_>>();
                let selection = Select::new()
                    .with_prompt("Select root directory")
                    .default(0)
                    .items(&items)
                    .interact_opt()
                    .context("failed to select root directory")?;
                Ok(selection.map(|idx| self.pji.roots()[idx].clone()))
            }
        }
    }

    pub fn add(&mut self, repo_input: &str, depth: Option<u32>, cd: bool) -> Result<()> {
        let Some(root) = self.get_working_root()? else {
            return Ok(());
        };
        let repo_uri_str = self.pji.expand_git_url(repo_input);
        if self.pji.is_repository_registered(&repo_uri_str, &root)? {
            Self::warn_message(&format!(
                "Repository '{}' already exists in pji.",
                repo_uri_str
            ));
            if cd {
                let git = Pji::parse_git_url(&repo_uri_str)?;
                let repo_dir = Pji::repository_path(&root, &git);
                self.record_open(&repo_dir)?;
                self.exec_into_dir(&repo_dir)?;
            }
            return Ok(());
        }

        let git = Pji::parse_git_url(&repo_uri_str)?;
        let repo_dir = Pji::repository_path(&root, &git);
        println!(
            "Cloning '{}' into '{}'...",
            repo_uri_str,
            repo_dir.display()
        );
        let repo = self
            .pji
            .clone_repository_with_options(
                &repo_uri_str,
                &root,
                &CloneOptions {
                    depth,
                    inherit_stdio: self.options.interactive,
                },
            )
            .with_context(|| {
                format!(
                    "failed to clone '{}' into '{}'",
                    repo_uri_str,
                    repo_dir.display()
                )
            })?;
        self.pji
            .save()
            .context("failed to save pji metadata after adding repository")?;

        Self::success_message(&format!(
            "✨ Repository '{}' added to '{}'.",
            &repo.git.original,
            &repo.dir.display()
        ));
        if cd {
            self.record_open(&repo.dir)?;
            return self.exec_into_dir(&repo.dir);
        }
        if self.options.interactive {
            Self::copy_to_clipboard(
                &format!("cd {}", repo.dir.display()),
                "Paste to navigate to the repository.",
            )?;
        } else {
            println!("{}", repo.dir.display());
        }
        Ok(())
    }

    pub fn remove(&mut self, query: Option<&str>, yes: bool) -> Result<()> {
        let query = query.unwrap_or("");
        let Some(repo) = self.select_repository_to_remove(query)? else {
            if query.is_empty() {
                Self::warn_message("No repositories found in pji.");
            } else {
                Self::warn_message(&format!("No repository matched '{}'.", query));
            }
            return Ok(());
        };

        let confirmation = self.confirm_or_require_yes(
            &format!(
                "Remove repository '{}/{}' from disk and pji?\nPath: {}",
                repo.git.owner,
                repo.git.name,
                repo.dir.display()
            ),
            yes,
        )?;
        if !confirmation {
            println!("✖️ Removal cancelled.");
            return Ok(());
        }

        if repo.dir.exists() {
            println!("Removing directory '{}'...", repo.dir.display());
            remove_dir_all(&repo.dir)
                .with_context(|| format!("failed to remove directory '{}'", repo.dir.display()))?;
        } else {
            Self::warn_message(&format!(
                "Directory '{}' is already missing from disk; unregistering from pji.",
                repo.dir.display()
            ));
        }
        let removed_empty_dirs = Pji::prune_empty_parent_dirs(&repo.dir, &repo.root);
        for dir in &removed_empty_dirs {
            println!("🧹 Removed empty directory '{}'.", dir.display());
        }
        self.pji
            .unregister_repository(&repo.git.original, &repo.root)?;
        self.pji
            .save()
            .context("failed to save pji metadata after removing repository")?;
        Self::success_message(&format!(
            "🗑️ Repository '{}' removed successfully from '{}'.",
            repo.git.original,
            repo.dir.display()
        ));
        Ok(())
    }

    fn select_repository_to_remove(&self, query: &str) -> Result<Option<Repository>> {
        let mut repos = self.pji.repositories_by_last_opened();
        if let Some(root) = &self.options.root {
            repos.retain(|repo| &repo.root == root);
        }
        if !query.is_empty() {
            repos.retain(|repo| Self::repo_matches(repo, query));
        }

        if repos.len() == 1 {
            return Ok(repos.pop());
        }
        if !self.options.interactive {
            return Self::select_single_repository(repos, query);
        }
        if repos.is_empty() {
            return Ok(None);
        }

        let items = repos
            .iter()
            .map(|repo| {
                format!(
                    "{}/{}  {}",
                    repo.git.owner,
                    repo.git.name,
                    repo.dir.display()
                )
            })
            .collect::<Vec<_>>();
        let selection = FuzzySelect::new()
            .with_prompt("Select repository to remove")
            .default(0)
            .highlight_matches(true)
            .max_length(10)
            .items(&items)
            .interact_opt()
            .context("failed to select repository to remove")?;

        Ok(selection.and_then(|idx| repos.get(idx).cloned()))
    }

    pub fn list(&mut self, long_format: bool, json: bool, sort: ListSort) -> Result<()> {
        let mut repos = match sort {
            ListSort::Recent => self.pji.repositories_by_last_opened(),
            ListSort::Frecency => self.pji.repositories_by_frecency(),
            ListSort::Name => {
                let mut repos = self.pji.repositories();
                repos.sort_by(|a, b| {
                    a.git
                        .owner
                        .to_lowercase()
                        .cmp(&b.git.owner.to_lowercase())
                        .then_with(|| a.git.name.to_lowercase().cmp(&b.git.name.to_lowercase()))
                        .then_with(|| a.dir.cmp(&b.dir))
                });
                repos
            }
            ListSort::Opens => {
                let mut repos = self.pji.repositories();
                repos.sort_by(|a, b| {
                    b.open_count
                        .cmp(&a.open_count)
                        .then_with(|| b.last_opened_at.cmp(&a.last_opened_at))
                });
                repos
            }
        };

        if let Some(root) = &self.options.root {
            repos.retain(|repo| &repo.root == root);
        }

        if json {
            let entries: Vec<ListEntryJson> = repos
                .into_iter()
                .map(|repo| {
                    let exists = repo.dir.exists();
                    let worktrees = if !exists {
                        0
                    } else if !Self::may_have_linked_worktrees(&repo.dir) {
                        1
                    } else {
                        self.pji
                            .list_worktrees(&repo.dir)
                            .map(|wts| wts.count())
                            .unwrap_or(1)
                    };
                    ListEntryJson {
                        repo,
                        exists,
                        worktrees,
                    }
                })
                .collect();
            let mut out = io::stdout().lock();
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&entries)
                    .context("failed to serialize repository list")?
            )?;
            return Ok(());
        }

        if long_format {
            self.print_compact_repo_list(&repos, Self::terminal_width())?;
        } else {
            let mut out = io::stdout().lock();
            for repo in &repos {
                writeln!(out, "{}", repo.dir.display())?;
            }
        }
        Ok(())
    }

    pub fn status(&self, all: bool, json: bool) -> Result<()> {
        let report = self.pji.status(&StatusOptions {
            root: self.options.root.clone(),
            include_clean: all,
        });

        if json {
            let mut out = io::stdout().lock();
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&report)
                    .context("failed to serialize status report")?
            )?;
            return Ok(());
        }

        Self::print_status_report(&report, all)
    }

    fn print_status_report(report: &StatusReport, show_all: bool) -> Result<()> {
        let mut out = io::stdout().lock();
        if report.entries.is_empty() {
            writeln!(
                out,
                "🚀 {}",
                style(format!(
                    "All {} checked clean.",
                    Self::repo_count(report.scanned)
                ))
                .green()
            )?;
            return Ok(());
        }

        let mut table = Table::new();
        table.set_header(vec!["Repo", "Branch", "Sync", "Changes", "Extra"]);

        for entry in &report.entries {
            let repo_name = format!("{}/{}", entry.repo.git.owner, entry.repo.git.name);
            let branch = if entry.missing {
                "missing".to_string()
            } else if entry.unreadable {
                "unreadable".to_string()
            } else {
                entry
                    .branch
                    .clone()
                    .unwrap_or_else(|| "detached".to_string())
            };
            let sync = Self::format_sync(entry);
            let changes = Self::format_changes(entry);
            let extra = Self::format_extra(entry);

            table.add_row(vec![repo_name, branch, sync, changes, extra]);
        }
        writeln!(out, "{table}")?;

        if show_all {
            writeln!(
                out,
                "\n{} scanned, {} need attention.",
                Self::repo_count(report.scanned),
                report.attention_count
            )?;
        } else {
            writeln!(
                out,
                "\n{} of {} need attention (pass `--all` to include clean repositories).",
                report.attention_count,
                Self::repo_count(report.scanned)
            )?;
        }
        Ok(())
    }

    fn format_sync(entry: &RepoStatus) -> String {
        if entry.missing || entry.unreadable {
            return "-".to_string();
        }
        let mut parts = Vec::new();
        if entry.ahead > 0 {
            parts.push(format!("↑{}", entry.ahead));
        }
        if entry.behind > 0 {
            parts.push(format!("↓{}", entry.behind));
        }
        if parts.is_empty() {
            if entry.has_upstream {
                "✓".to_string()
            } else {
                "-".to_string()
            }
        } else {
            parts.join(" ")
        }
    }

    fn format_changes(entry: &RepoStatus) -> String {
        if entry.missing {
            return "missing".to_string();
        }
        if entry.unreadable {
            return "error".to_string();
        }
        let mut parts = Vec::new();
        if entry.staged > 0 {
            parts.push(format!("+{}", entry.staged));
        }
        if entry.unstaged > 0 {
            parts.push(format!("~{}", entry.unstaged));
        }
        if entry.untracked > 0 {
            parts.push(format!("?{}", entry.untracked));
        }
        if parts.is_empty() {
            "clean".to_string()
        } else {
            parts.join(" ")
        }
    }

    fn format_extra(entry: &RepoStatus) -> String {
        let mut parts = Vec::new();
        if entry.stashes > 0 {
            parts.push(format!("{} stash", entry.stashes));
        }
        if entry.linked_worktrees > 0 {
            parts.push(format!("{} wt", entry.linked_worktrees));
        }
        parts.join(", ")
    }

    fn print_compact_repo_list(&self, repos: &[Repository], width: usize) -> Result<()> {
        let width = width.max(48);
        let repo_width = (width / 3).clamp(18, 34);
        let path_width = width.saturating_sub(repo_width + 11).max(12);
        let mut out = io::stdout().lock();

        writeln!(
            out,
            "{:<repo_width$} {:>3} {:>5} path",
            "repo",
            "wt",
            "opens",
            repo_width = repo_width
        )?;
        writeln!(out, "{}", "-".repeat(width.min(repo_width + path_width + 11)))?;

        for repo in repos {
            let repo_name = format!("{}/{}", repo.git.owner, repo.git.name);
            let worktree_count = if !repo.dir.exists() {
                "missing".to_string()
            } else if !Self::may_have_linked_worktrees(&repo.dir) {
                "-".to_string()
            } else {
                match self.pji.list_worktrees(&repo.dir) {
                    Ok(wts) if wts.has_linked() => format!("{}", wts.count()),
                    Ok(_) | Err(PjiError::InvalidWorktree(_)) => "-".to_string(),
                    Err(err) => return Err(err).context("failed to list worktrees"),
                }
            };
            writeln!(
                out,
                "{:<repo_width$} {:>3} {:>5} {}",
                Self::truncate_middle(&repo_name, repo_width),
                Self::truncate_middle(&worktree_count, 3),
                repo.open_count,
                Self::truncate_middle(&Self::repo_display_path(repo), path_width),
                repo_width = repo_width
            )?;
        }

        Ok(())
    }

    fn may_have_linked_worktrees(repo_dir: &Path) -> bool {
        let dot_git = repo_dir.join(".git");
        if !dot_git.is_dir() {
            return true;
        }
        fs::read_dir(dot_git.join("worktrees"))
            .ok()
            .is_some_and(|mut entries| entries.next().is_some())
    }

    fn repo_display_path(repo: &Repository) -> String {
        repo.dir
            .strip_prefix(&repo.root)
            .unwrap_or(&repo.dir)
            .display()
            .to_string()
    }

    fn terminal_width() -> usize {
        let term = Term::stdout();
        if term.is_term() {
            usize::from(term.size().1)
        } else if let Ok(columns) = env::var("COLUMNS") {
            columns.parse().unwrap_or(120)
        } else {
            120
        }
    }

    fn truncate_middle(value: &str, max_chars: usize) -> String {
        let len = value.chars().count();
        if len <= max_chars {
            return value.to_string();
        }
        if max_chars <= 3 {
            return ".".repeat(max_chars);
        }

        let keep = max_chars - 3;
        let front = keep.div_ceil(2);
        let back = keep / 2;
        let prefix: String = value.chars().take(front).collect();
        let suffix: String = value
            .chars()
            .rev()
            .take(back)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("{prefix}...{suffix}")
    }

    pub fn find(&mut self, query: &str) -> Result<()> {
        let Some(repo) = self.find_repo("🔍 Search and select repository", query)? else {
            return Ok(());
        };
        self.record_open(&repo.dir)?;

        if !self.options.interactive {
            println!("{}", repo.dir.display());
            return Ok(());
        }

        match self.pji.list_worktrees(&repo.dir) {
            Ok(worktrees) if worktrees.has_linked() => {
                if let Some(wt) = self.select_worktree(&worktrees, "")? {
                    return self.exec_into_dir(&wt.path);
                }
            }
            Ok(_) | Err(PjiError::InvalidWorktree(_)) => {}
            Err(err) => return Err(err).context("failed to list worktrees"),
        }

        self.exec_into_dir(&repo.dir)
    }

    pub fn scan(&mut self) -> Result<()> {
        for root in self.pji.roots() {
            println!("🔍 Scanning {}...", root.display());
        }

        let report = self.pji.scan().context("failed to scan repositories")?;
        for repo in &report.added {
            println!("  ✨ Added: {}", repo.dir.display());
        }

        if !report.issues.is_empty() {
            Self::warn_message("The following paths were found but are not valid pji repositories or have an unexpected structure:");
            for issue in &report.issues {
                println!("  - {} ({})", issue.path.display(), issue.message);
            }
        }

        self.pji
            .save()
            .context("failed to save pji metadata after scanning repositories")?;
        if !report.added.is_empty() {
            let repo_str = if report.added.len() == 1 {
                "repository"
            } else {
                "repositories"
            };
            Self::success_message(&format!(
                "Scan complete. {} new {} added.",
                report.added.len(),
                repo_str
            ));
        } else {
            Self::success_message("Scan complete. No new repositories found.");
        }
        Ok(())
    }

    pub fn stale(
        &mut self,
        days: Option<i64>,
        limit: Option<usize>,
        size: bool,
        json: bool,
        prune: bool,
        yes: bool,
    ) -> Result<()> {
        let defaults = StaleOptions::default();
        let options = StaleOptions {
            min_idle_days: days.unwrap_or(defaults.min_idle_days),
            limit,
            // Deleting is the one moment where the freed space is worth the
            // extra filesystem walk, so measure it without being asked.
            with_size: size || prune,
        };

        let report = self.pji.stale(&options);

        if json {
            let mut out = io::stdout().lock();
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&report)
                    .context("failed to serialize stale report")?
            )?;
            return Ok(());
        }

        Self::print_stale_report(&report, &options)?;

        if prune {
            self.prune_stale(&report, yes)?;
        }
        Ok(())
    }

    /// Delete stale repositories after an explicit selection.
    ///
    /// Only unguarded entries are pre-selected; anything a guard objected to has
    /// to be ticked by hand, so a single careless `--yes` can never discard
    /// uncommitted or unpushed work.
    fn prune_stale(&mut self, report: &StaleReport, yes: bool) -> Result<()> {
        if report.entries.is_empty() {
            self.unregister_missing(report, yes)?;
            return Ok(());
        }

        let selected = self.select_stale_to_prune(&report.entries, yes)?;
        if selected.is_empty() {
            println!("✖️ Nothing selected, no repository was deleted.");
            self.unregister_missing(report, yes)?;
            return Ok(());
        }

        let guarded = selected
            .iter()
            .filter(|entry| !entry.is_safe_to_remove())
            .count();
        let reclaimable: u64 = selected.iter().filter_map(|entry| entry.size_bytes).sum();
        let mut message = format!(
            "Delete {} from disk and pji? This cannot be undone.\nFreeing about {}.",
            Self::repo_count(selected.len()),
            Self::humanize_size(reclaimable)
        );
        if guarded > 0 {
            let warning = if guarded == 1 {
                "1 of them carries a warning about work you may lose.".to_string()
            } else {
                format!("{guarded} of them carry warnings about work you may lose.")
            };
            message.push_str(&format!("\n{}", style(warning).yellow()));
        }

        if !self.confirm_or_require_yes(&message, yes)? {
            println!("✖️ Prune cancelled.");
            return Ok(());
        }

        let mut freed = 0u64;
        let mut removed = 0usize;
        let mut removed_empty_dirs = Vec::new();
        let mut failures = Vec::new();
        for entry in &selected {
            let repo = &entry.repo;
            match remove_dir_all(&repo.dir) {
                Ok(()) => {}
                Err(err) => {
                    failures.push(format!("{}: {err}", repo.dir.display()));
                    continue;
                }
            }
            removed_empty_dirs.extend(Pji::prune_empty_parent_dirs(&repo.dir, &repo.root));
            if let Err(err) = self
                .pji
                .unregister_repository(&repo.git.original, &repo.root)
            {
                failures.push(format!("{}: {err}", repo.dir.display()));
                continue;
            }
            removed += 1;
            freed += entry.size_bytes.unwrap_or(0);
            println!("🗑️ {}", repo.dir.display());
        }
        for dir in &removed_empty_dirs {
            println!("🧹 Removed empty directory '{}'.", dir.display());
        }

        // Persist whatever succeeded before reporting failures, so a partial
        // run never leaves metadata pointing at deleted directories.
        self.pji
            .save()
            .context("failed to save pji metadata after pruning repositories")?;

        if removed > 0 {
            Self::success_message(&format!(
                "Removed {}, freed {}.",
                Self::repo_count(removed),
                Self::humanize_size(freed)
            ));
        }
        if !failures.is_empty() {
            Self::warn_message("Some repositories could not be removed:");
            for failure in &failures {
                println!("  - {failure}");
            }
        }

        self.unregister_missing(report, yes)?;
        Ok(())
    }

    fn select_stale_to_prune(&self, entries: &[StaleEntry], yes: bool) -> Result<Vec<StaleEntry>> {
        if !self.options.interactive {
            if !yes {
                return Err(anyhow!(
                    "`--prune` needs an interactive terminal to select repositories. \
                     Pass `--yes` to delete every repository that has no warning."
                ));
            }
            return Ok(Self::unguarded(entries));
        }

        let items = entries
            .iter()
            .map(|entry| {
                let notes = Self::stale_notes(entry);
                let size = entry
                    .size_bytes
                    .map(Self::humanize_size)
                    .unwrap_or_else(|| "?".to_string());
                let mut label = format!(
                    "{}/{}  {}  {}",
                    entry.repo.git.owner,
                    entry.repo.git.name,
                    Self::humanize_idle(entry.idle_days),
                    size
                );
                if !notes.is_empty() {
                    label.push_str(&format!("  {notes}"));
                }
                label
            })
            .collect::<Vec<_>>();
        let defaults = entries
            .iter()
            .map(|entry| entry.is_safe_to_remove())
            .collect::<Vec<_>>();

        let selection = MultiSelect::new()
            .with_prompt("Space to toggle, enter to confirm, esc to cancel")
            .items(&items)
            .defaults(&defaults)
            .interact_opt()
            .context("failed to select repositories to prune")?;

        Ok(selection
            .unwrap_or_default()
            .into_iter()
            .filter_map(|idx| entries.get(idx).cloned())
            .collect())
    }

    /// The entries no guard objected to, i.e. the set that may be deleted
    /// without a human looking at it.
    fn unguarded(entries: &[StaleEntry]) -> Vec<StaleEntry> {
        entries
            .iter()
            .filter(|entry| entry.is_safe_to_remove())
            .cloned()
            .collect()
    }

    /// Drop metadata for repositories whose directory is already gone. Nothing
    /// is deleted here, so this only ever needs one confirmation.
    fn unregister_missing(&mut self, report: &StaleReport, yes: bool) -> Result<()> {
        if report.missing.is_empty() {
            return Ok(());
        }

        let confirmed = self.confirm_or_require_yes(
            &format!(
                "Unregister {} missing from disk?",
                Self::repo_count(report.missing.len())
            ),
            yes,
        )?;
        if !confirmed {
            return Ok(());
        }

        let mut removed_empty_dirs = Vec::new();
        for repo in &report.missing {
            self.pji
                .unregister_repository(&repo.git.original, &repo.root)
                .with_context(|| format!("failed to unregister '{}'", repo.dir.display()))?;
            removed_empty_dirs.extend(Pji::prune_empty_parent_dirs(&repo.dir, &repo.root));
        }
        self.pji
            .save()
            .context("failed to save pji metadata after unregistering missing repositories")?;
        for dir in &removed_empty_dirs {
            println!("🧹 Removed empty directory '{}'.", dir.display());
        }
        Self::success_message(&format!(
            "Unregistered {}.",
            Self::repo_count(report.missing.len())
        ));
        Ok(())
    }

    /// "1 repository" rather than "1 repositories".
    fn repo_count(count: usize) -> String {
        if count == 1 {
            "1 repository".to_string()
        } else {
            format!("{count} repositories")
        }
    }

    fn print_stale_report(report: &StaleReport, options: &StaleOptions) -> Result<()> {
        let mut out = io::stdout().lock();
        if report.entries.is_empty() {
            writeln!(
                out,
                "🚀 {}",
                style(format!(
                    "No repository has been idle for {} days or more.",
                    options.min_idle_days
                ))
                .green()
            )?;
        } else {
            let mut table = Table::new();
            let mut header = vec!["Repo", "Idle", "Ops"];
            if options.with_size {
                header.push("Size");
            }
            header.push("Notes");
            table.set_header(header);

            for entry in &report.entries {
                let mut row = vec![
                    format!("{}/{}", entry.repo.git.owner, entry.repo.git.name),
                    Self::humanize_idle(entry.idle_days),
                    entry.ops.to_string(),
                ];
                if options.with_size {
                    row.push(
                        entry
                            .size_bytes
                            .map(Self::humanize_size)
                            .unwrap_or_default(),
                    );
                }
                row.push(Self::stale_notes(entry));
                table.add_row(row);
            }
            writeln!(out, "{table}")?;

            let safe = report
                .entries
                .iter()
                .filter(|entry| entry.is_safe_to_remove())
                .count();
            writeln!(
                out,
                "\n{} of {} repositories idle for {}+ days, {} safe to remove.",
                report.entries.len(),
                report.scanned,
                options.min_idle_days,
                style(safe).green()
            )?;

            if options.with_size {
                let reclaimable: u64 = report
                    .entries
                    .iter()
                    .filter(|entry| entry.is_safe_to_remove())
                    .filter_map(|entry| entry.size_bytes)
                    .sum();
                writeln!(out, "Reclaimable: {}", Self::humanize_size(reclaimable))?;
            }
        }

        if !report.missing.is_empty() {
            writeln!(
                out,
                "⚠️  {}",
                style("Registered in pji but missing from disk:").yellow()
            )?;
            for repo in &report.missing {
                writeln!(out, "  - {}", repo.dir.display())?;
            }
            writeln!(out, "Run `pji stale --prune` to unregister them.")?;
        }
        Ok(())
    }

    /// Why the repository is listed, followed by any reason to keep it.
    fn stale_notes(entry: &StaleEntry) -> String {
        let mut notes = Vec::new();
        if entry.clone_only {
            notes.push("never used".to_string());
        }
        notes.extend(
            entry
                .guards
                .iter()
                .map(|guard| format!("⚠ {}", guard.label())),
        );
        notes.join(", ")
    }

    fn humanize_idle(days: Option<i64>) -> String {
        match days {
            None => "unknown".to_string(),
            Some(days) if days < 1 => "today".to_string(),
            Some(days) if days < 60 => format!("{days}d"),
            Some(days) if days < 365 => format!("{}mo", days / 30),
            Some(days) => format!("{:.1}y", days as f64 / 365.0),
        }
    }

    fn humanize_size(bytes: u64) -> String {
        const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];

        let mut size = bytes as f64;
        let mut unit = 0;
        while size >= 1024.0 && unit < UNITS.len() - 1 {
            size /= 1024.0;
            unit += 1;
        }

        if unit == 0 {
            format!("{bytes}B")
        } else {
            format!("{size:.1}{}", UNITS[unit])
        }
    }

    pub fn clean() -> Result<()> {
        if let Ok(config_path) = Pji::config_file_path() {
            if config_path.exists() {
                remove_file(&config_path).with_context(|| {
                    format!("failed to remove config file '{}'", config_path.display())
                })?;
            }
        }

        if let Ok(metadata_path) = Pji::metadata_file_path() {
            if metadata_path.exists() {
                remove_file(&metadata_path).with_context(|| {
                    format!(
                        "failed to remove metadata file '{}'",
                        metadata_path.display()
                    )
                })?;
            }
        }

        Self::success_message("🧹 Project data cleaned successfully.");
        Ok(())
    }

    pub fn open_home(&mut self, query: Option<String>) -> Result<()> {
        let repo = match query {
            Some(query) => {
                let Some(repo) = self.find_repo("Open repo: ", &query)? else {
                    return Ok(());
                };
                repo
            }
            None => self
                .get_cwd_repo()
                .context("No repo found in current directory")?,
        };

        let url = repo
            .home_url()
            .ok_or_else(|| anyhow!("No home URL found for {}", repo.git.original))?;
        Self::open_url(&url)
    }

    pub fn open_pr(&self, pr: Option<u32>) -> Result<()> {
        let repo = self
            .get_cwd_repo()
            .context("No repo found in current directory")?;

        let url = repo
            .pull_request_url(pr)
            .ok_or_else(|| anyhow!("No PR found for {}", repo.git.original))?;
        Self::open_url(&url)
    }

    pub fn open_issue(&self, issue: Option<u32>) -> Result<()> {
        let repo = self
            .get_cwd_repo()
            .context("No repo found in current directory")?;
        let url = repo
            .issue_url(issue)
            .ok_or_else(|| anyhow!("No issue found for {}", repo.git.original))?;
        Self::open_url(&url)
    }

    fn get_cwd_repo(&self) -> Option<Repository> {
        let cwd = env::current_dir().ok()?;
        let repo_dir = Pji::resolve_git_dir(&cwd).unwrap_or(cwd);
        self.pji.resolve_repository(&repo_dir)
    }

    fn open_url(url: &str) -> Result<()> {
        println!("🌐 Opening URL in browser: {}", style(url).cyan());
        webbrowser::open(url).with_context(|| format!("failed to open browser for '{url}'"))?;
        Ok(())
    }

    fn find_repo(&self, prompt: &str, query: &str) -> Result<Option<Repository>> {
        let mut repos = self.pji.repositories_by_frecency();
        if let Some(root) = &self.options.root {
            repos.retain(|repo| &repo.root == root);
        }
        if repos.is_empty() {
            return Ok(None);
        }

        if !self.options.interactive {
            // Scripts need deterministic output; fuzzy selection is only safe
            // when the query resolves to exactly one repository.
            let matches = repos
                .into_iter()
                .filter(|repo| Self::repo_matches(repo, query))
                .collect::<Vec<_>>();
            return Self::select_single_repository(matches, query);
        }

        let mut counts = std::collections::HashMap::new();
        for repo in &repos {
            let key = format!("{}/{}", repo.git.owner, repo.git.name);
            *counts.entry(key).or_insert(0) += 1;
        }

        let items = repos
            .iter()
            .map(|repo| {
                let key = format!("{}/{}", repo.git.owner, repo.git.name);
                if *counts.get(&key).unwrap_or(&0) > 1 {
                    repo.dir.display().to_string()
                } else {
                    key
                }
            })
            .collect::<Vec<String>>();

        let selection = FuzzySelect::new()
            .with_prompt(prompt)
            .with_initial_text(query)
            .default(0)
            .highlight_matches(true)
            .max_length(10)
            .items(&items)
            .interact_opt()
            .context("failed to select repository")?;

        Ok(selection.and_then(|idx| repos.get(idx).cloned()))
    }

    fn success_message(message: &str) {
        println!("🚀 {}", style(message).green());
    }

    fn warn_message(message: &str) {
        println!("⚠️  {}", style(message).yellow());
    }

    fn copy_to_clipboard(text: &str, context_message: &str) -> Result<()> {
        Clipboard::new()
            .context("can't find clipboard")?
            .set_text(text)
            .context("can't set clipboard")?;

        println!(
            "📋 Copied \"{}\" to clipboard. {}",
            style(text).green(),
            context_message
        );
        Ok(())
    }

    fn confirm(message: &str) -> Result<bool> {
        let confirmation = Confirm::new()
            .with_prompt(format!("❓ {}", style(message).yellow()))
            .interact_opt()
            .context("failed to read confirmation")?;
        Ok(confirmation.unwrap_or(false))
    }

    fn confirm_or_require_yes(&self, message: &str, yes: bool) -> Result<bool> {
        if yes {
            return Ok(true);
        }

        if !self.options.interactive {
            return Err(anyhow!(
                "{} Pass `--yes` to confirm in non-interactive mode.",
                message
            ));
        }

        Self::confirm(message)
    }

    fn input_text(prompt: &str, default: Option<String>) -> Result<Option<String>> {
        let term = Term::stderr();
        let prompt_text = match default.as_deref() {
            Some(default) => format!("{} [{}]: ", prompt, default),
            None => format!("{}: ", prompt),
        };

        term.write_str(&prompt_text)?;
        term.flush()?;

        let mut input = String::new();
        loop {
            match term.read_key()? {
                Key::Enter => {
                    term.write_line("")?;
                    if input.is_empty() {
                        return Ok(default);
                    }
                    return Ok(Some(input));
                }
                Key::Escape => {
                    term.write_line("")?;
                    return Ok(None);
                }
                Key::Backspace => {
                    if input.pop().is_some() {
                        term.clear_chars(1)?;
                    }
                }
                Key::Char(ch) if !ch.is_ascii_control() => {
                    input.push(ch);
                    term.write_str(&ch.to_string())?;
                }
                _ => {}
            }
            term.flush()?;
        }
    }

    pub fn worktree_list(&mut self, query: Option<String>, json: bool) -> Result<()> {
        let repo_dir = match self.get_worktree_repo_dir(query)? {
            Some(dir) => dir,
            None => {
                if json {
                    return Err(anyhow!("no repository found"));
                }
                Self::warn_message("No repository found.");
                return Ok(());
            }
        };

        match self.pji.list_worktrees(&repo_dir) {
            Ok(worktrees) => {
                if json {
                    let payload = WorktreeListJson {
                        repo_dir,
                        count: worktrees.count(),
                        main: worktrees.main,
                        linked: worktrees.linked,
                    };
                    let mut out = io::stdout().lock();
                    writeln!(
                        out,
                        "{}",
                        serde_json::to_string_pretty(&payload)
                            .context("failed to serialize worktree list")?
                    )?;
                    return Ok(());
                }

                let mut table = Table::new();
                table.set_header(vec!["Path", "Branch", "Status"]);

                for wt in worktrees.all() {
                    let status = if wt.is_main {
                        "main".to_string()
                    } else if wt.locked {
                        "locked".to_string()
                    } else if wt.prunable {
                        "prunable".to_string()
                    } else {
                        "".to_string()
                    };

                    table.add_row(vec![
                        wt.path.display().to_string(),
                        wt.branch.clone().unwrap_or_else(|| {
                            format!("({})", &wt.commit[..8.min(wt.commit.len())])
                        }),
                        status,
                    ]);
                }

                let mut out = io::stdout().lock();
                writeln!(out, "{table}")?;
                writeln!(out, "\nTotal: {} worktree(s)", worktrees.count())?;
            }
            Err(PjiError::InvalidWorktree(_)) => {
                if json {
                    return Err(anyhow!("no worktrees found for '{}'", repo_dir.display()));
                }
                println!("No worktrees found for this repository.");
            }
            Err(err) => return Err(err).context("failed to list worktrees"),
        }
        Ok(())
    }

    pub fn worktree_switch(&mut self, query: Option<String>) -> Result<()> {
        let repo_dir = match self.get_worktree_repo_dir(None)? {
            Some(dir) => dir,
            None => {
                Self::warn_message("No repository found in current directory.");
                return Ok(());
            }
        };

        let worktrees = match self.pji.list_worktrees(&repo_dir) {
            Ok(wts) if wts.count() > 1 => wts,
            Ok(_) => {
                Self::warn_message("Only one worktree exists. Nothing to switch to.");
                return Ok(());
            }
            Err(PjiError::InvalidWorktree(_)) => {
                Self::warn_message("No worktrees found for this repository.");
                return Ok(());
            }
            Err(err) => return Err(err).context("failed to list worktrees"),
        };

        if let Some(wt) = self.select_worktree(&worktrees, query.as_deref().unwrap_or(""))? {
            // Switching worktrees is a repository open just like `pji find`.
            self.record_open(&repo_dir)?;
            self.exec_into_dir(&wt.path)?;
        }
        Ok(())
    }

    /// Record an open and persist it immediately, since the process may hand
    /// over to a shell right afterwards and never return.
    fn record_open(&mut self, repo_dir: &PathBuf) -> Result<()> {
        if !self.pji.record_open(repo_dir) {
            return Ok(());
        }
        self.pji
            .save()
            .context("failed to save pji metadata before opening repository")
    }

    pub fn worktree_add(
        &mut self,
        branch: Option<String>,
        path: Option<PathBuf>,
        base_branch: Option<String>,
        create_new: bool,
        no_include: bool,
    ) -> Result<()> {
        let repo_dir = match self.get_worktree_repo_dir(None)? {
            Some(dir) => dir,
            None => {
                Self::warn_message("No repository found in current directory.");
                return Ok(());
            }
        };

        let branch_from_args = branch.is_some();
        let (final_branch, create_new, base_branch) = match branch {
            Some(branch) => {
                if !create_new && base_branch.is_none() {
                    // If the user passed a remote branch like `origin/feat`, create a
                    // local tracking branch `feat` based on `origin/feat`.
                    let remote_branches = self.pji.remote_branches(&repo_dir);
                    if remote_branches.contains(&branch) {
                        let local = Self::local_branch_from_remote(&branch);
                        (local, true, Some(branch))
                    } else {
                        (branch, false, None)
                    }
                } else {
                    (branch, create_new || base_branch.is_some(), base_branch)
                }
            }
            None if self.options.interactive => match self.select_branch_for_worktree(&repo_dir)? {
                Some(result) => result,
                None => return Ok(()),
            },
            None => {
                return Err(anyhow!(
                    "branch is required in non-interactive mode; pass `pji -n wt add <BRANCH>`"
                ))
            }
        };

        let default_path = Pji::default_worktree_path(&repo_dir, &final_branch);
        let worktree_path = match path {
            Some(path) => path,
            None if branch_from_args || !self.options.interactive => default_path,
            None => {
                let Some(worktree_path) =
                    Self::input_text("Worktree path", Some(default_path.display().to_string()))?
                else {
                    return Ok(());
                };
                PathBuf::from(worktree_path)
            }
        };

        let created_path = self.pji.add_worktree(AddWorktreeRequest {
            repo_dir: repo_dir.clone(),
            branch: final_branch,
            path: Some(worktree_path),
            create_branch: create_new,
            base_branch,
        })?;

        let copied_includes = if no_include {
            Vec::new()
        } else {
            self.pji
                .copy_worktree_includes(&repo_dir, &created_path)
                .context("failed to copy files from .worktreeinclude")?
        };

        if self.options.interactive {
            Self::success_message(&format!("Worktree created at '{}'", created_path.display()));
            if !copied_includes.is_empty() {
                println!(
                    "📋 Copied {} file(s) from .worktreeinclude: {}",
                    copied_includes.len(),
                    copied_includes
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        } else if !copied_includes.is_empty() {
            eprintln!(
                "Copied {} file(s) from .worktreeinclude: {}",
                copied_includes.len(),
                copied_includes
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        self.exec_into_dir(&created_path)
    }

    fn local_branch_from_remote(remote_branch: &str) -> String {
        remote_branch
            .split_once('/')
            .map(|(_, local)| local.to_string())
            .unwrap_or_else(|| remote_branch.to_string())
    }

    fn select_branch_for_worktree(
        &self,
        repo_dir: &PathBuf,
    ) -> Result<Option<(String, bool, Option<String>)>> {
        let source_options = vec!["Local branch", "Remote branch", "New branch"];
        let source_selection = Select::new()
            .with_prompt("Select branch source")
            .default(0)
            .items(&source_options)
            .interact_opt()
            .context("failed to select branch source")?;

        let result = match source_selection {
            Some(0) => {
                let local_branches = self.pji.local_branches(repo_dir);
                if local_branches.is_empty() {
                    Self::warn_message("No local branches found.");
                    return Ok(None);
                }

                let local_branches = Self::prioritize_main_branch(local_branches, "main");
                let selection = FuzzySelect::new()
                    .with_prompt("Select local branch")
                    .default(0)
                    .highlight_matches(true)
                    .max_length(10)
                    .items(&local_branches)
                    .interact_opt()
                    .context("failed to select local branch")?;

                selection.map(|idx| (local_branches[idx].clone(), false, None))
            }
            Some(1) => {
                let remote_branches = self.pji.remote_branches(repo_dir);
                if remote_branches.is_empty() {
                    Self::warn_message("No remote branches found. Try running 'git fetch' first.");
                    return Ok(None);
                }

                let remote_branches = Self::prioritize_main_branch(remote_branches, "origin/main");
                let selection = FuzzySelect::new()
                    .with_prompt("Select remote branch")
                    .default(0)
                    .highlight_matches(true)
                    .max_length(10)
                    .items(&remote_branches)
                    .interact_opt()
                    .context("failed to select remote branch")?;

                selection.map(|idx| {
                    let remote = remote_branches[idx].clone();
                    let local = Self::local_branch_from_remote(&remote);
                    (local, true, Some(remote))
                })
            }
            Some(2) => {
                let Some(new_branch_name) = Self::input_text("Enter new branch name", None)? else {
                    return Ok(None);
                };

                if new_branch_name.is_empty() {
                    Self::warn_message("Branch name cannot be empty.");
                    return Ok(None);
                }

                let mut all_branches: Vec<String> = Vec::new();
                all_branches.extend(self.pji.remote_branches(repo_dir));
                all_branches.extend(self.pji.local_branches(repo_dir));

                if all_branches.is_empty() {
                    return Ok(Some((new_branch_name, true, None)));
                }

                let all_branches = Self::prioritize_main_branch(all_branches, "origin/main");
                let selection = FuzzySelect::new()
                    .with_prompt("Select base branch")
                    .default(0)
                    .highlight_matches(true)
                    .max_length(10)
                    .items(&all_branches)
                    .interact_opt()
                    .context("failed to select base branch")?;

                selection.map(|idx| (new_branch_name, true, Some(all_branches[idx].clone())))
            }
            _ => None,
        };
        Ok(result)
    }

    fn prioritize_main_branch(mut branches: Vec<String>, preferred: &str) -> Vec<String> {
        if let Some(idx) = branches.iter().position(|b| b == preferred) {
            let branch = branches.remove(idx);
            branches.insert(0, branch);
        } else if preferred == "origin/main" {
            if let Some(idx) = branches.iter().position(|b| b == "main") {
                let branch = branches.remove(idx);
                branches.insert(0, branch);
            }
        }
        branches
    }

    pub fn worktree_remove(
        &mut self,
        worktree: Option<String>,
        force: bool,
        yes: bool,
        delete_branch: bool,
    ) -> Result<()> {
        let repo_dir = match self.get_worktree_repo_dir(None)? {
            Some(dir) => dir,
            None => {
                Self::warn_message("No repository found in current directory.");
                return Ok(());
            }
        };

        let worktrees = match self.pji.list_worktrees(&repo_dir) {
            Ok(wts) if !wts.linked.is_empty() => wts,
            Ok(_) => {
                Self::warn_message("No linked worktrees to remove.");
                return Ok(());
            }
            Err(PjiError::InvalidWorktree(_)) => {
                Self::warn_message("No worktrees found for this repository.");
                return Ok(());
            }
            Err(err) => return Err(err).context("failed to list worktrees"),
        };

        let selected_wt = match worktree {
            Some(wt_str) => {
                let matches = worktrees
                    .linked
                    .iter()
                    .filter(|wt| Self::worktree_matches(wt, &wt_str))
                    .collect::<Vec<_>>();
                match Self::select_single_worktree(matches, &wt_str)? {
                    Some(wt) => wt.clone(),
                    None => {
                        Self::warn_message(&format!("Worktree '{}' not found.", wt_str));
                        return Ok(());
                    }
                }
            }
            None => {
                if !self.options.interactive {
                    return Err(anyhow!(
                        "worktree path or branch is required in non-interactive mode"
                    ));
                }
                let items: Vec<String> = worktrees
                    .linked
                    .iter()
                    .map(|wt| {
                        format!(
                            "{} ({})",
                            wt.branch.as_deref().unwrap_or("detached"),
                            wt.path.display()
                        )
                    })
                    .collect();

                let selection = FuzzySelect::new()
                    .with_prompt("Select worktree to remove")
                    .default(0)
                    .highlight_matches(true)
                    .items(&items)
                    .interact_opt()
                    .context("failed to select worktree to remove")?;

                let Some(selection) = selection else {
                    return Ok(());
                };
                worktrees.linked[selection].clone()
            }
        };

        let confirm_msg = match (delete_branch, selected_wt.branch.as_deref()) {
            (true, Some(branch)) => format!(
                "Remove worktree at '{}' and delete branch '{}'?",
                selected_wt.path.display(),
                branch
            ),
            _ => format!("Remove worktree at '{}'?", selected_wt.path.display()),
        };

        if !self.confirm_or_require_yes(&confirm_msg, yes)? {
            println!("Removal cancelled.");
            return Ok(());
        }

        self.pji.remove_worktree(RemoveWorktreeRequest {
            repo_dir: repo_dir.clone(),
            worktree_path: selected_wt.path.clone(),
            force,
        })?;
        Self::success_message(&format!(
            "Worktree '{}' removed successfully.",
            selected_wt.path.display()
        ));

        if delete_branch {
            if let Some(branch) = selected_wt.branch.as_deref() {
                self.pji
                    .delete_branch(&repo_dir, branch, force)
                    .with_context(|| {
                        format!(
                            "worktree was removed, but failed to delete branch '{branch}' \
                             (pass `--force` to force delete an unmerged branch)"
                        )
                    })?;
                Self::success_message(&format!("Branch '{branch}' deleted."));
            } else {
                Self::warn_message("Worktree had a detached HEAD; no branch to delete.");
            }
        }
        Ok(())
    }

    pub fn worktree_prune(&self) -> Result<()> {
        let repo_dir = match self.get_cwd_repo_dir() {
            Some(dir) => dir,
            None => {
                Self::warn_message("No repository found in current directory.");
                return Ok(());
            }
        };

        let output = self.pji.prune_worktrees(&repo_dir)?;
        if output.is_empty() {
            println!("No stale worktree entries to prune.");
        } else {
            println!("{}", output);
            Self::success_message("Worktree pruning complete.");
        }
        Ok(())
    }

    fn get_worktree_repo_dir(&self, query: Option<String>) -> Result<Option<PathBuf>> {
        let repo_dir = match query {
            Some(q) => self
                .find_repo("Select repository: ", &q)?
                .map(|repo| repo.dir),
            None => self.get_cwd_repo_dir(),
        };
        Ok(repo_dir)
    }

    fn get_cwd_repo_dir(&self) -> Option<PathBuf> {
        let cwd = env::current_dir().ok()?;
        Pji::resolve_git_dir(&cwd)
            .or_else(|| self.pji.resolve_repository(&cwd).map(|repo| repo.dir))
    }

    fn select_worktree<'a>(
        &self,
        worktrees: &'a WorktreeList,
        query: &str,
    ) -> Result<Option<&'a Worktree>> {
        let all_worktrees = worktrees.all();

        if !self.options.interactive {
            let matches = all_worktrees
                .iter()
                .copied()
                .filter(|wt| Self::worktree_matches(wt, query))
                .collect::<Vec<_>>();
            return Self::select_single_worktree(matches, query);
        }

        let items: Vec<String> = all_worktrees
            .iter()
            .map(|wt| {
                let status = if wt.is_main { " (main)" } else { "" };
                format!(
                    "{}{}  {}",
                    wt.branch.as_deref().unwrap_or("detached"),
                    status,
                    wt.path.display()
                )
            })
            .collect();

        let selection = FuzzySelect::new()
            .with_prompt("Select worktree")
            .with_initial_text(query)
            .default(0)
            .highlight_matches(true)
            .max_length(10)
            .items(&items)
            .interact_opt()
            .context("failed to select worktree")?;

        Ok(selection.and_then(|idx| all_worktrees.get(idx).copied()))
    }

    fn try_handoff_to_parent_shell(dir: &Path) -> Result<bool> {
        let Some(cd_file) = env::var_os(PJI_CD_FILE_ENV) else {
            return Ok(false);
        };
        if cd_file.is_empty() {
            return Ok(false);
        }
        fs::write(&cd_file, dir.to_string_lossy().as_bytes())
            .with_context(|| format!("failed to write target path to {}", PJI_CD_FILE_ENV))?;
        Ok(true)
    }

    #[cfg(unix)]
    fn exec_into_dir(&self, dir: &PathBuf) -> Result<()> {
        if !self.options.interactive {
            // In non-interactive mode, return a path the caller can consume
            // instead of replacing the process with an interactive shell.
            let mut out = io::stdout().lock();
            writeln!(out, "{}", dir.display())?;
            return Ok(());
        }

        if Self::try_handoff_to_parent_shell(dir)? {
            return Ok(());
        }

        let shell = env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
        let err = Command::new(&shell).current_dir(dir).exec();

        Err(anyhow!(
            "failed to exec shell in '{}': {}",
            dir.display(),
            err
        ))
    }

    #[cfg(windows)]
    fn exec_into_dir(&self, dir: &PathBuf) -> Result<()> {
        if !self.options.interactive {
            // In non-interactive mode, return a path the caller can consume
            // instead of spawning an interactive shell.
            let mut out = io::stdout().lock();
            writeln!(out, "{}", dir.display())?;
            return Ok(());
        }

        if Self::try_handoff_to_parent_shell(dir)? {
            return Ok(());
        }

        let shell = env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string());

        Command::new(&shell)
            .current_dir(dir)
            .spawn()
            .and_then(|mut child| child.wait())
            .with_context(|| format!("failed to spawn shell in '{}'", dir.display()))?;
        Ok(())
    }

    fn repo_matches(repo: &Repository, query: &str) -> bool {
        let query = query.to_lowercase();
        let owner_repo = format!("{}/{}", repo.git.owner, repo.git.name).to_lowercase();
        query.is_empty()
            || owner_repo.contains(&query)
            || repo.git.owner.to_lowercase().contains(&query)
            || repo.git.name.to_lowercase().contains(&query)
            || repo.git.original.to_lowercase().contains(&query)
            || repo.dir.to_string_lossy().to_lowercase().contains(&query)
    }

    fn repo_exact_matches(repo: &Repository, query: &str) -> bool {
        if query.is_empty() {
            return false;
        }
        let query = query.to_lowercase();
        let owner_repo = format!("{}/{}", repo.git.owner, repo.git.name).to_lowercase();
        owner_repo == query
            || repo.git.name.to_lowercase() == query
            || repo.git.original.to_lowercase() == query
            || repo.dir.to_string_lossy().to_lowercase() == query
    }

    fn select_single_repository(repos: Vec<Repository>, query: &str) -> Result<Option<Repository>> {
        match repos.len() {
            0 => Ok(None),
            1 => Ok(repos.into_iter().next()),
            _ => {
                let exact: Vec<Repository> = repos
                    .iter()
                    .filter(|repo| Self::repo_exact_matches(repo, query))
                    .cloned()
                    .collect();
                if exact.len() == 1 {
                    return Ok(exact.into_iter().next());
                }

                let matches = repos
                    .iter()
                    .map(|repo| repo.dir.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                if query.is_empty() {
                    Err(anyhow!(
                        "repository query is required in non-interactive mode; multiple repositories are available: {}",
                        matches
                    ))
                } else {
                    Err(anyhow!(
                        "repository query '{}' matched multiple repositories: {}",
                        query,
                        matches
                    ))
                }
            }
        }
    }

    fn worktree_matches(worktree: &Worktree, query: &str) -> bool {
        let query = query.to_lowercase();
        query.is_empty()
            || worktree
                .branch
                .as_deref()
                .unwrap_or("detached")
                .to_lowercase()
                .contains(&query)
            || worktree
                .path
                .to_string_lossy()
                .to_lowercase()
                .contains(&query)
            || worktree.display_name().to_lowercase().contains(&query)
    }

    fn worktree_exact_matches(worktree: &Worktree, query: &str) -> bool {
        if query.is_empty() {
            return false;
        }
        let query = query.to_lowercase();
        worktree
            .branch
            .as_deref()
            .is_some_and(|branch| branch.to_lowercase() == query)
            || worktree.path.to_string_lossy().to_lowercase() == query
            || worktree
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.to_lowercase() == query)
    }

    fn select_single_worktree<'a>(
        worktrees: Vec<&'a Worktree>,
        query: &str,
    ) -> Result<Option<&'a Worktree>> {
        match worktrees.len() {
            0 => Ok(None),
            1 => Ok(worktrees.into_iter().next()),
            _ => {
                let exact: Vec<&'a Worktree> = worktrees
                    .iter()
                    .copied()
                    .filter(|wt| Self::worktree_exact_matches(wt, query))
                    .collect();
                if exact.len() == 1 {
                    return Ok(exact.into_iter().next());
                }

                let matches = worktrees
                    .iter()
                    .map(|wt| wt.path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                if query.is_empty() {
                    Err(anyhow!(
                        "worktree query is required in non-interactive mode; multiple worktrees are available: {}",
                        matches
                    ))
                } else {
                    Err(anyhow!(
                        "worktree query '{}' matched multiple worktrees: {}",
                        query,
                        matches
                    ))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use pji::{GitUrl, Protocol, StaleGuard};

    #[test]
    fn idle_time_is_rendered_at_a_useful_resolution() {
        assert_eq!(PjiApp::humanize_idle(None), "unknown");
        assert_eq!(PjiApp::humanize_idle(Some(0)), "today");
        assert_eq!(PjiApp::humanize_idle(Some(12)), "12d");
        assert_eq!(PjiApp::humanize_idle(Some(180)), "6mo");
        assert_eq!(PjiApp::humanize_idle(Some(400)), "1.1y");
    }

    #[test]
    fn sizes_below_a_kilobyte_keep_byte_precision() {
        assert_eq!(PjiApp::humanize_size(0), "0B");
        assert_eq!(PjiApp::humanize_size(999), "999B");
    }

    #[test]
    fn sizes_scale_up_to_the_largest_fitting_unit() {
        assert_eq!(PjiApp::humanize_size(2048), "2.0KB");
        assert_eq!(PjiApp::humanize_size(5 * 1024 * 1024), "5.0MB");
        assert_eq!(PjiApp::humanize_size(3 * 1024 * 1024 * 1024), "3.0GB");
    }

    fn entry(name: &str, guards: Vec<StaleGuard>) -> StaleEntry {
        let now = Utc::now();
        StaleEntry {
            repo: Repository {
                git: GitUrl {
                    hostname: "github.com".to_string(),
                    owner: "owner".to_string(),
                    name: name.to_string(),
                    protocol: Protocol::Ssh,
                    original: format!("git@github.com:owner/{name}.git"),
                },
                dir: PathBuf::from(format!("/root/github.com/owner/{name}")),
                root: PathBuf::from("/root"),
                created_at: now,
                last_opened_at: now,
                open_count: 0,
            },
            last_activity: Some(now),
            idle_days: Some(365),
            ops: 1,
            clone_only: true,
            size_bytes: Some(1024),
            guards,
        }
    }

    #[test]
    fn only_unguarded_repositories_are_deleted_without_review() {
        let entries = vec![
            entry("clean", vec![]),
            entry("dirty", vec![StaleGuard::Dirty]),
            entry("unpushed", vec![StaleGuard::Unpushed(2)]),
            entry("unknown", vec![StaleGuard::Unknown("dirty".to_string())]),
        ];

        let selected = PjiApp::unguarded(&entries);

        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].repo.git.name, "clean");
    }

    #[test]
    fn a_single_repository_is_not_pluralized() {
        assert_eq!(PjiApp::repo_count(1), "1 repository");
        assert_eq!(PjiApp::repo_count(0), "0 repositories");
        assert_eq!(PjiApp::repo_count(4), "4 repositories");
    }

    #[test]
    fn a_failed_probe_keeps_a_repository_out_of_the_automatic_selection() {
        // "we could not tell" must never be treated as "nothing to lose".
        let entries = vec![entry("unknown", vec![StaleGuard::Unknown("remote".into())])];

        assert!(PjiApp::unguarded(&entries).is_empty());
    }

    #[test]
    fn exact_match_disambiguates_prefix_sharing_repositories() {
        let pji_repo = entry("pji", vec![]).repo;
        let pji_docs = entry("pji-docs", vec![]).repo;

        let selected = PjiApp::select_single_repository(
            vec![pji_repo.clone(), pji_docs.clone()],
            "owner/pji",
        )
        .unwrap()
        .unwrap();
        assert_eq!(selected.git.name, "pji");

        let selected_by_name =
            PjiApp::select_single_repository(vec![pji_repo.clone(), pji_docs.clone()], "pji")
                .unwrap()
                .unwrap();
        assert_eq!(selected_by_name.git.name, "pji");

        assert!(PjiApp::select_single_repository(vec![pji_repo, pji_docs], "pj").is_err());
    }

    #[test]
    fn exact_match_disambiguates_prefix_sharing_worktrees() {
        let wt1 = Worktree {
            path: PathBuf::from("/root/pji.worktrees/feat"),
            branch: Some("feat".to_string()),
            commit: "abc12345".to_string(),
            is_main: false,
            locked: false,
            prunable: false,
        };
        let wt2 = Worktree {
            path: PathBuf::from("/root/pji.worktrees/feat-2"),
            branch: Some("feat-2".to_string()),
            commit: "def67890".to_string(),
            is_main: false,
            locked: false,
            prunable: false,
        };

        let selected = PjiApp::select_single_worktree(vec![&wt1, &wt2], "feat")
            .unwrap()
            .unwrap();
        assert_eq!(selected.branch.as_deref(), Some("feat"));

        assert!(PjiApp::select_single_worktree(vec![&wt1, &wt2], "fea").is_err());
    }
}
