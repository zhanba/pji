use anyhow::{anyhow, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use dialoguer::{console::style, Confirm};
use directories::UserDirs;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const SKILL_NAME: &str = "pji";
pub const SKILL_FILE_NAME: &str = "SKILL.md";
pub const BUNDLED_SKILL_MD: &str = include_str!("../skills/pji/SKILL.md");

#[derive(Debug, Args)]
#[command(flatten_help = true)]
pub struct SkillArgs {
    #[command(subcommand)]
    pub command: SkillCommands,
}

#[derive(Debug, Subcommand)]
pub enum SkillCommands {
    /// Print the bundled SKILL.md to stdout
    Show,
    /// Install the pji agent skill into one or more skill directories
    Install {
        #[command(flatten)]
        target: SkillTargetArgs,
        /// Overwrite existing SKILL.md if its content differs
        #[arg(short, long)]
        force: bool,
    },
    /// Remove the installed pji agent skill
    Uninstall {
        #[command(flatten)]
        target: SkillTargetArgs,
    },
    /// Show target skill installation path(s) and status
    Path {
        #[command(flatten)]
        target: SkillTargetArgs,
    },
}

#[derive(Debug, Clone, Args)]
pub struct SkillTargetArgs {
    /// Target agent skill directory (repeatable; defaults to universal `agents`)
    #[arg(short, long = "agent", value_enum, conflicts_with = "dir")]
    pub agents: Vec<SkillAgent>,
    /// Install into the current project directory instead of the user home directory
    #[arg(short, long, conflicts_with = "dir")]
    pub project: bool,
    /// Install into a custom skills root directory (<DIR>/pji/SKILL.md)
    #[arg(short, long, value_name = "DIR")]
    pub dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum)]
pub enum SkillAgent {
    /// Universal Agent Skills directory (~/.agents/skills or .agents/skills)
    Agents,
    /// Claude Code (~/.claude/skills or .claude/skills)
    Claude,
    /// OpenAI Codex (~/.codex/skills or .codex/skills)
    Codex,
    /// Cursor (~/.cursor/skills or .cursor/skills)
    Cursor,
    /// Antigravity (~/.gemini/antigravity/skills or .agent/skills)
    Antigravity,
    /// All supported agent skill directories
    All,
}

impl SkillAgent {
    const ALL_CONCRETE: [Self; 5] = [
        Self::Agents,
        Self::Claude,
        Self::Codex,
        Self::Cursor,
        Self::Antigravity,
    ];

    fn expand(agents: &[Self]) -> Vec<Self> {
        let requested = if agents.is_empty() {
            vec![Self::Agents]
        } else {
            agents.to_vec()
        };

        let mut seen = HashSet::new();
        let mut expanded = Vec::new();
        for agent in &requested {
            let items: &[Self] = match agent {
                Self::All => &Self::ALL_CONCRETE,
                other => std::slice::from_ref(other),
            };
            for &item in items {
                if seen.insert(item) {
                    expanded.push(item);
                }
            }
        }
        expanded
    }

    fn skills_root(self, home: &Path, cwd: &Path, project: bool) -> PathBuf {
        if project {
            match self {
                Self::Agents => cwd.join(".agents").join("skills"),
                Self::Claude => cwd.join(".claude").join("skills"),
                Self::Codex => cwd.join(".codex").join("skills"),
                Self::Cursor => cwd.join(".cursor").join("skills"),
                Self::Antigravity => cwd.join(".agent").join("skills"),
                Self::All => unreachable!("SkillAgent::All is expanded before resolving paths"),
            }
        } else {
            match self {
                Self::Agents => home.join(".agents").join("skills"),
                Self::Claude => home.join(".claude").join("skills"),
                Self::Codex => home.join(".codex").join("skills"),
                Self::Cursor => home.join(".cursor").join("skills"),
                Self::Antigravity => home.join(".gemini").join("antigravity").join("skills"),
                Self::All => unreachable!("SkillAgent::All is expanded before resolving paths"),
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstallOutcome {
    Installed,
    Updated,
    UpToDate,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkillStatus {
    Installed,
    Outdated,
    NotInstalled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UninstallOutcome {
    Removed,
    RemovedFileKeptDir,
    NotInstalled,
}

pub fn run(args: SkillArgs, interactive: bool) -> Result<()> {
    match args.command {
        SkillCommands::Show => {
            let mut out = io::stdout().lock();
            write!(out, "{BUNDLED_SKILL_MD}")?;
            Ok(())
        }
        SkillCommands::Install { target, force } => {
            let paths = resolve_skill_files(&target)?;
            for file in paths {
                let outcome = install_skill_file(&file, BUNDLED_SKILL_MD, force, interactive)?;
                match outcome {
                    InstallOutcome::Installed => {
                        println!("{} Installed skill to {}", style("✔").green(), file.display());
                    }
                    InstallOutcome::Updated => {
                        println!("{} Updated skill at {}", style("✔").green(), file.display());
                    }
                    InstallOutcome::UpToDate => {
                        println!("{} Already up to date: {}", style("✔").green(), file.display());
                    }
                    InstallOutcome::Skipped => {
                        println!("{} Skipped {}", style("⚠").yellow(), file.display());
                    }
                }
            }
            Ok(())
        }
        SkillCommands::Uninstall { target } => {
            let paths = resolve_skill_files(&target)?;
            for file in paths {
                match uninstall_skill_file(&file)? {
                    UninstallOutcome::Removed => {
                        println!("{} Removed skill at {}", style("✔").green(), file.display());
                    }
                    UninstallOutcome::RemovedFileKeptDir => {
                        println!(
                            "{} Removed {} (kept parent directory because other files remain)",
                            style("⚠").yellow(),
                            file.display()
                        );
                    }
                    UninstallOutcome::NotInstalled => {
                        println!("Not installed: {}", file.display());
                    }
                }
            }
            Ok(())
        }
        SkillCommands::Path { target } => {
            let paths = resolve_skill_files(&target)?;
            let mut out = io::stdout().lock();
            for file in paths {
                if !interactive {
                    writeln!(out, "{}", file.display())?;
                } else {
                    let status = match inspect_skill_file(&file, BUNDLED_SKILL_MD) {
                        SkillStatus::Installed => style("installed").green(),
                        SkillStatus::Outdated => style("outdated").yellow(),
                        SkillStatus::NotInstalled => style("not installed").dim(),
                    };
                    writeln!(out, "{}  ({status})", file.display())?;
                }
            }
            Ok(())
        }
    }
}

fn resolve_skill_files(target: &SkillTargetArgs) -> Result<Vec<PathBuf>> {
    if let Some(dir) = &target.dir {
        return Ok(vec![skill_file_in_root(dir)]);
    }

    let home = UserDirs::new()
        .map(|dirs| dirs.home_dir().to_path_buf())
        .ok_or_else(|| anyhow!("could not determine user home directory"))?;
    let cwd = env::current_dir().context("failed to determine current working directory")?;

    Ok(resolve_skill_files_with_bases(&home, &cwd, target))
}

fn resolve_skill_files_with_bases(
    home: &Path,
    cwd: &Path,
    target: &SkillTargetArgs,
) -> Vec<PathBuf> {
    if let Some(dir) = &target.dir {
        return vec![skill_file_in_root(dir)];
    }

    SkillAgent::expand(&target.agents)
        .into_iter()
        .map(|agent| skill_file_in_root(&agent.skills_root(home, cwd, target.project)))
        .collect()
}

fn skill_file_in_root(skills_root: &Path) -> PathBuf {
    skills_root.join(SKILL_NAME).join(SKILL_FILE_NAME)
}

fn inspect_skill_file(file: &Path, expected_content: &str) -> SkillStatus {
    match fs::read_to_string(file) {
        Ok(existing) if existing == expected_content => SkillStatus::Installed,
        Ok(_) => SkillStatus::Outdated,
        Err(_) => SkillStatus::NotInstalled,
    }
}

fn install_skill_file(
    file: &Path,
    content: &str,
    force: bool,
    interactive: bool,
) -> Result<InstallOutcome> {
    if file.exists() {
        let existing = fs::read_to_string(file)
            .with_context(|| format!("failed to read existing skill '{}'", file.display()))?;
        if existing == content {
            return Ok(InstallOutcome::UpToDate);
        }

        if !force {
            if !interactive {
                return Err(anyhow!(
                    "skill already exists with different content at '{}'; pass `--force` to overwrite",
                    file.display()
                ));
            }
            let confirmed = Confirm::new()
                .with_prompt(format!(
                    "Skill at '{}' differs from bundled version. Overwrite?",
                    file.display()
                ))
                .default(true)
                .interact()
                .context("failed to confirm skill overwrite")?;
            if !confirmed {
                return Ok(InstallOutcome::Skipped);
            }
        }

        fs::write(file, content)
            .with_context(|| format!("failed to update skill '{}'", file.display()))?;
        return Ok(InstallOutcome::Updated);
    }

    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory '{}'", parent.display()))?;
    }
    fs::write(file, content)
        .with_context(|| format!("failed to write skill '{}'", file.display()))?;
    Ok(InstallOutcome::Installed)
}

fn uninstall_skill_file(file: &Path) -> Result<UninstallOutcome> {
    if !file.exists() {
        return Ok(UninstallOutcome::NotInstalled);
    }

    fs::remove_file(file)
        .with_context(|| format!("failed to remove skill file '{}'", file.display()))?;

    if let Some(skill_dir) = file.parent() {
        let is_empty = fs::read_dir(skill_dir)
            .with_context(|| format!("failed to inspect directory '{}'", skill_dir.display()))?
            .next()
            .is_none();
        if is_empty {
            fs::remove_dir(skill_dir)
                .with_context(|| format!("failed to remove directory '{}'", skill_dir.display()))?;
            return Ok(UninstallOutcome::Removed);
        }
        return Ok(UninstallOutcome::RemovedFileKeptDir);
    }

    Ok(UninstallOutcome::Removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!("pji-skill-test-{label}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bundled_skill_has_valid_frontmatter() {
        assert!(BUNDLED_SKILL_MD.starts_with("---\n"));
        assert!(BUNDLED_SKILL_MD.contains("\nname: pji\n"));
        assert!(BUNDLED_SKILL_MD.contains("\ndescription: "));
    }

    #[test]
    fn defaults_to_universal_agents_dir() {
        let home = PathBuf::from("/home/alice");
        let cwd = PathBuf::from("/work/demo");
        let target = SkillTargetArgs {
            agents: vec![],
            project: false,
            dir: None,
        };

        assert_eq!(
            resolve_skill_files_with_bases(&home, &cwd, &target),
            vec![PathBuf::from("/home/alice/.agents/skills/pji/SKILL.md")]
        );
    }

    #[test]
    fn resolves_project_paths_for_all_agents() {
        let home = PathBuf::from("/home/alice");
        let cwd = PathBuf::from("/work/demo");
        let target = SkillTargetArgs {
            agents: vec![SkillAgent::All],
            project: true,
            dir: None,
        };

        assert_eq!(
            resolve_skill_files_with_bases(&home, &cwd, &target),
            vec![
                PathBuf::from("/work/demo/.agents/skills/pji/SKILL.md"),
                PathBuf::from("/work/demo/.claude/skills/pji/SKILL.md"),
                PathBuf::from("/work/demo/.codex/skills/pji/SKILL.md"),
                PathBuf::from("/work/demo/.cursor/skills/pji/SKILL.md"),
                PathBuf::from("/work/demo/.agent/skills/pji/SKILL.md"),
            ]
        );
    }

    #[test]
    fn deduplicates_repeated_agents() {
        let home = PathBuf::from("/home/alice");
        let cwd = PathBuf::from("/work/demo");
        let target = SkillTargetArgs {
            agents: vec![SkillAgent::Claude, SkillAgent::Claude, SkillAgent::Agents],
            project: false,
            dir: None,
        };

        assert_eq!(
            resolve_skill_files_with_bases(&home, &cwd, &target),
            vec![
                PathBuf::from("/home/alice/.claude/skills/pji/SKILL.md"),
                PathBuf::from("/home/alice/.agents/skills/pji/SKILL.md"),
            ]
        );
    }

    #[test]
    fn custom_dir_overrides_agent_paths() {
        let home = PathBuf::from("/home/alice");
        let cwd = PathBuf::from("/work/demo");
        let target = SkillTargetArgs {
            agents: vec![],
            project: false,
            dir: Some(PathBuf::from("/custom/skills")),
        };

        assert_eq!(
            resolve_skill_files_with_bases(&home, &cwd, &target),
            vec![PathBuf::from("/custom/skills/pji/SKILL.md")]
        );
    }

    #[test]
    fn install_update_and_uninstall_lifecycle() {
        let root = unique_temp_dir("lifecycle");
        let skill_file = skill_file_in_root(&root);

        assert_eq!(
            inspect_skill_file(&skill_file, BUNDLED_SKILL_MD),
            SkillStatus::NotInstalled
        );

        assert_eq!(
            install_skill_file(&skill_file, BUNDLED_SKILL_MD, false, false).unwrap(),
            InstallOutcome::Installed
        );
        assert_eq!(
            inspect_skill_file(&skill_file, BUNDLED_SKILL_MD),
            SkillStatus::Installed
        );

        // Re-installing identical content is idempotent even without --force.
        assert_eq!(
            install_skill_file(&skill_file, BUNDLED_SKILL_MD, false, false).unwrap(),
            InstallOutcome::UpToDate
        );

        // Modified content requires --force in non-interactive mode.
        fs::write(&skill_file, "old skill").unwrap();
        assert_eq!(
            inspect_skill_file(&skill_file, BUNDLED_SKILL_MD),
            SkillStatus::Outdated
        );
        assert!(install_skill_file(&skill_file, BUNDLED_SKILL_MD, false, false).is_err());

        assert_eq!(
            install_skill_file(&skill_file, BUNDLED_SKILL_MD, true, false).unwrap(),
            InstallOutcome::Updated
        );
        assert_eq!(
            fs::read_to_string(&skill_file).unwrap(),
            BUNDLED_SKILL_MD
        );

        assert_eq!(
            uninstall_skill_file(&skill_file).unwrap(),
            UninstallOutcome::Removed
        );
        assert!(!skill_file.parent().unwrap().exists());

        assert_eq!(
            uninstall_skill_file(&skill_file).unwrap(),
            UninstallOutcome::NotInstalled
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn uninstall_keeps_directory_when_extra_files_exist() {
        let root = unique_temp_dir("keep-dir");
        let skill_file = skill_file_in_root(&root);
        install_skill_file(&skill_file, BUNDLED_SKILL_MD, false, false).unwrap();
        let extra = skill_file.parent().unwrap().join("notes.md");
        fs::write(&extra, "custom note").unwrap();

        assert_eq!(
            uninstall_skill_file(&skill_file).unwrap(),
            UninstallOutcome::RemovedFileKeptDir
        );
        assert!(!skill_file.exists());
        assert!(extra.exists());

        fs::remove_dir_all(&root).unwrap();
    }
}
