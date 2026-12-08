use anyhow::Result;
use clap::{Command, ValueEnum};
use clap_complete::{generate, Shell as CompletionShell};
use std::io::{self, Write};

/// Environment variable set by the `pji init` shell wrapper so interactive
/// navigation commands can hand back a target directory for the parent shell to
/// `cd` into without spawning a nested subshell.
pub const PJI_CD_FILE_ENV: &str = "PJI_CD_FILE";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InitShell {
    Zsh,
    Bash,
    Fish,
}

pub fn print_init_script(shell: InitShell) -> Result<()> {
    let script = init_script(shell);
    let mut out = io::stdout().lock();
    write!(out, "{script}")?;
    Ok(())
}

pub fn init_script(shell: InitShell) -> &'static str {
    match shell {
        InitShell::Zsh => ZSH_INIT,
        InitShell::Bash => BASH_INIT,
        InitShell::Fish => FISH_INIT,
    }
}

pub fn print_completions(shell: CompletionShell, cmd: &mut Command) -> Result<()> {
    let mut buf = Vec::new();
    generate(shell, cmd, "pji", &mut buf);
    let mut out = io::stdout().lock();
    out.write_all(&buf)?;
    Ok(())
}

const ZSH_INIT: &str = r#"# Add to ~/.zshrc:
#   eval "$(pji init zsh)"
pji() {
  local __pji_cd_file
  __pji_cd_file="$(mktemp -t pji-cd.XXXXXX)" || return 1
  PJI_CD_FILE="$__pji_cd_file" command pji "$@"
  local __pji_status=$?
  local __pji_target=""
  if [ $__pji_status -eq 0 ] && [ -s "$__pji_cd_file" ]; then
    __pji_target="$(cat "$__pji_cd_file")"
  fi
  rm -f "$__pji_cd_file"
  if [ -n "$__pji_target" ]; then
    builtin cd -- "$__pji_target" || return $?
  fi
  return $__pji_status
}
"#;

const BASH_INIT: &str = r#"# Add to ~/.bashrc:
#   eval "$(pji init bash)"
pji() {
  local __pji_cd_file
  __pji_cd_file="$(mktemp -t pji-cd.XXXXXX)" || return 1
  PJI_CD_FILE="$__pji_cd_file" command pji "$@"
  local __pji_status=$?
  local __pji_target=""
  if [ $__pji_status -eq 0 ] && [ -s "$__pji_cd_file" ]; then
    __pji_target="$(cat "$__pji_cd_file")"
  fi
  rm -f "$__pji_cd_file"
  if [ -n "$__pji_target" ]; then
    builtin cd -- "$__pji_target" || return $?
  fi
  return $__pji_status
}
"#;

const FISH_INIT: &str = r#"# Add to ~/.config/fish/config.fish:
#   pji init fish | source
function pji --wraps pji --description 'Manage and jump to Git repositories with pji'
  set -l __pji_cd_file (mktemp -t pji-cd.XXXXXX); or return 1
  PJI_CD_FILE="$__pji_cd_file" command pji $argv
  set -l __pji_status $status
  set -l __pji_target ""
  if test $__pji_status -eq 0; and test -s "$__pji_cd_file"
    set __pji_target (cat "$__pji_cd_file")
  end
  rm -f "$__pji_cd_file"
  if test -n "$__pji_target"
    builtin cd -- "$__pji_target"; or return $status
  end
  return $__pji_status
end
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_scripts_wire_cd_file_env_for_all_shells() {
        for shell in [InitShell::Zsh, InitShell::Bash, InitShell::Fish] {
            let script = init_script(shell);
            assert!(script.contains(PJI_CD_FILE_ENV));
            assert!(script.contains("command pji"));
            assert!(script.contains("builtin cd"));
        }
    }
}
