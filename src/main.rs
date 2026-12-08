use clap::{Args, Parser, Subcommand};
use dialoguer::console::{user_attended, user_attended_stderr};
use std::io::{self, IsTerminal};
use std::path::PathBuf;

mod app;
mod skill;

use app::{AppOptions, PjiApp};
use skill::SkillArgs;

/// A CLI for managing, finding, and opening Git repositories.
#[derive(Debug, Parser)]
#[command(name = "pji")]
#[command(version, about = "A CLI for managing, finding, and opening Git repositories.", long_about = None)]
struct Cli {
    /// Force non-interactive mode; also auto-enabled when not attached to a terminal
    #[arg(short = 'n', long, global = true)]
    non_interactive: bool,

    /// Select a root directory without prompting
    #[arg(long, global = true, value_name = "DIR")]
    root: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,

    /// Optional query for fuzzy search (shorthand for 'pji find <query>')
    query: Option<String>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Configure the root directory for your repositories
    Config {
        /// Root directory to add
        root: Option<PathBuf>,
    },
    /// Add a git repository
    Add {
        /// git repository url
        git: String,
    },
    /// Remove a git repository
    Remove {
        /// Optional query used to select the repository
        query: Option<String>,
        /// Skip confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// List all git repositories
    List {
        #[arg(short, long)]
        long: bool,
    },
    /// Fuzzy search for git repositories
    Find { query: Option<String> },
    /// Scan all git repositories in the root directory and save their information
    Scan,
    /// List repositories that show no recent activity
    Stale {
        /// Minimum number of days without activity
        #[arg(short, long, value_name = "N")]
        days: Option<i64>,
        /// Show at most this many repositories
        #[arg(short, long, value_name = "N")]
        limit: Option<usize>,
        /// Measure on-disk size (walks every file, slower)
        #[arg(short, long)]
        size: bool,
        /// Print the report as JSON
        #[arg(long, conflicts_with = "prune")]
        json: bool,
        /// Select stale repositories and delete them from disk
        #[arg(short, long)]
        prune: bool,
        /// Skip confirmation prompts while pruning
        #[arg(short = 'y', long, requires = "prune")]
        yes: bool,
    },
    /// Clean pji metadata and configuration
    Clean,
    /// Open a git repository page (e.g., home, PR, issue) in the browser
    Open(OpenArgs),
    /// Manage git worktrees
    #[command(alias = "wt")]
    Worktree(WorktreeArgs),
    /// Show, install, or uninstall the pji AI agent skill
    Skill(SkillArgs),
}

#[derive(Debug, Args)]
#[command(flatten_help = true)]
struct WorktreeArgs {
    #[command(subcommand)]
    command: Option<WorktreeCommands>,
}

#[derive(Debug, Subcommand)]
enum WorktreeCommands {
    /// List worktrees for current or selected repository
    List {
        /// Optional query to filter/select repository
        query: Option<String>,
    },
    /// Fuzzy select and switch to a worktree
    #[command(alias = "sw")]
    Switch {
        /// Optional query to filter worktrees
        query: Option<String>,
    },
    /// Create a new worktree
    Add {
        /// Branch to check out or create
        branch: Option<String>,
        /// Worktree path. Defaults to the standard pji worktree path.
        #[arg(short, long, value_name = "PATH")]
        path: Option<PathBuf>,
        /// Base branch when creating a new branch
        #[arg(short = 'b', long, value_name = "BRANCH")]
        base: Option<String>,
        /// Create a new branch
        #[arg(long)]
        new_branch: bool,
    },
    /// Remove a worktree
    Remove {
        /// Path or name of the worktree to remove
        worktree: Option<String>,
        /// Force removal even if worktree is dirty
        #[arg(short, long)]
        force: bool,
        /// Skip confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Clean up stale worktree information
    Prune,
}

#[derive(Debug, Args)]
#[command(flatten_help = true)]
struct OpenArgs {
    #[command(subcommand)]
    command: Option<OpenCommands>,

    #[command(flatten)]
    home: OpenHomeArgs,
}

#[derive(Debug, Subcommand)]
enum OpenCommands {
    /// open a git repository home page in browser
    Home(OpenHomeArgs),
    /// open a git repository pull request page in browser
    PR {
        /// pull request number
        number: Option<u32>,
    },
    /// open a git repository issue page in browser
    Issue {
        /// issue number
        number: Option<u32>,
    },
}

#[derive(Debug, Args)]
struct OpenHomeArgs {
    /// git repository name. If it's empty pji will open repository based on current directory
    url: Option<String>,
}

fn main() -> anyhow::Result<()> {
    match run() {
        Ok(()) => Ok(()),
        Err(err) if is_broken_pipe(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

fn is_broken_pipe(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|io_err| io_err.kind() == io::ErrorKind::BrokenPipe)
    })
}

fn run() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let interactive = !cli.non_interactive && terminal_is_interactive();

    if let Some(Commands::Skill(args)) = cli.command {
        return skill::run(args, interactive);
    }

    let app_options = AppOptions {
        interactive,
        root: cli.root,
    };
    let mut app = PjiApp::new(app_options)?;

    match cli.command {
        Some(command) => match command {
            Commands::Config { root } => {
                app.start_config(root)?;
            }
            Commands::Add { git } => {
                app.add(git.as_str())?;
            }
            Commands::Remove { query, yes } => {
                app.remove(query.as_deref(), yes)?;
            }
            Commands::List { long } => {
                app.list(long)?;
            }
            Commands::Find { query } => {
                app.find(query.as_deref().unwrap_or(""))?;
            }
            Commands::Scan => {
                app.scan()?;
            }
            Commands::Stale {
                days,
                limit,
                size,
                json,
                prune,
                yes,
            } => {
                app.stale(days, limit, size, json, prune, yes)?;
            }
            Commands::Clean => PjiApp::clean()?,
            Commands::Open(args) => {
                let open_cmd = args.command.unwrap_or(OpenCommands::Home(args.home));
                match open_cmd {
                    OpenCommands::Home(home) => {
                        app.open_home(home.url)?;
                    }
                    OpenCommands::PR { number } => {
                        app.open_pr(number)?;
                    }
                    OpenCommands::Issue { number } => {
                        app.open_issue(number)?;
                    }
                }
            }
            Commands::Worktree(args) => {
                let wt_cmd = args
                    .command
                    .unwrap_or(WorktreeCommands::Switch { query: None });
                match wt_cmd {
                    WorktreeCommands::List { query } => {
                        app.worktree_list(query)?;
                    }
                    WorktreeCommands::Switch { query } => {
                        app.worktree_switch(query)?;
                    }
                    WorktreeCommands::Add {
                        branch,
                        path,
                        base,
                        new_branch,
                    } => {
                        app.worktree_add(branch, path, base, new_branch)?;
                    }
                    WorktreeCommands::Remove {
                        worktree,
                        force,
                        yes,
                    } => {
                        app.worktree_remove(worktree, force, yes)?;
                    }
                    WorktreeCommands::Prune => {
                        app.worktree_prune()?;
                    }
                }
            }
            Commands::Skill(_) => unreachable!("handled before initializing PjiApp"),
        },
        None => {
            // Default to find command when no subcommand is provided
            app.find(cli.query.as_deref().unwrap_or(""))?;
        }
    }

    Ok(())
}

fn terminal_is_interactive() -> bool {
    // A prompt-driven CLI needs all three streams attached: stdin for input,
    // stdout for shell handoff/output, and stderr for dialoguer prompts.
    io::stdin().is_terminal() && user_attended() && user_attended_stderr()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_query_is_optional() {
        let cli = Cli::try_parse_from(["pji", "remove"]).unwrap();

        assert!(matches!(
            cli.command,
            Some(Commands::Remove {
                query: None,
                yes: false
            })
        ));
    }

    #[test]
    fn pruning_cannot_be_hidden_behind_json_output() {
        assert!(Cli::try_parse_from(["pji", "stale", "--prune", "--json"]).is_err());
    }

    #[test]
    fn yes_alone_cannot_arm_a_deletion() {
        // `--yes` only ever means "skip the prompt", never "start pruning".
        assert!(Cli::try_parse_from(["pji", "stale", "--yes"]).is_err());
        assert!(Cli::try_parse_from(["pji", "stale", "--prune", "--yes"]).is_ok());
    }

    #[test]
    fn remove_accepts_a_short_query_and_yes() {
        let cli = Cli::try_parse_from(["pji", "remove", "pji", "--yes"]).unwrap();

        assert!(matches!(
            cli.command,
            Some(Commands::Remove {
                query: Some(query),
                yes: true
            }) if query == "pji"
        ));
    }

    #[test]
    fn skill_install_accepts_multiple_agents_and_project_flag() {
        let cli = Cli::try_parse_from([
            "pji", "skill", "install", "-a", "claude", "-a", "codex", "--project", "--force",
        ])
        .unwrap();

        assert!(matches!(
            cli.command,
            Some(Commands::Skill(SkillArgs {
                command: skill::SkillCommands::Install {
                    target: skill::SkillTargetArgs {
                        agents,
                        project: true,
                        dir: None,
                    },
                    force: true,
                }
            })) if agents == vec![skill::SkillAgent::Claude, skill::SkillAgent::Codex]
        ));
    }

    #[test]
    fn skill_dir_conflicts_with_agent_and_project() {
        assert!(
            Cli::try_parse_from(["pji", "skill", "install", "--dir", "/tmp", "--agent", "claude"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["pji", "skill", "install", "--dir", "/tmp", "--project"]).is_err()
        );
    }
}
