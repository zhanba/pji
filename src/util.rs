use std::{fs::read_dir, io, path::PathBuf, process::Command};

use crate::{
    error::PjiError,
    repo::{GitProtocol, GitURI},
};

pub(crate) fn parse_git_url(url: &str) -> Option<GitURI> {
    let trimmed = url.trim();
    parse_scp_ssh_git_url(trimmed)
        .or_else(|| parse_scheme_ssh_git_url(trimmed))
        .or_else(|| parse_http_git_url(trimmed))
}

fn parse_scp_ssh_git_url(url: &str) -> Option<GitURI> {
    let rest = url.strip_prefix("git@")?;
    let (hostname, path) = rest.split_once(':')?;
    if hostname.is_empty() || hostname.contains('/') {
        return None;
    }
    let (user, repo) = split_repo_path(path)?;

    Some(GitURI {
        hostname: hostname.to_string(),
        user: user.to_string(),
        repo: repo.to_string(),
        protocol: GitProtocol::Ssh,
        uri: url.to_string(),
    })
}

fn parse_scheme_ssh_git_url(url: &str) -> Option<GitURI> {
    let rest = url.strip_prefix("ssh://")?;
    let (authority, path) = rest.split_once('/')?;
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let hostname = host_port
        .split_once(':')
        .map(|(host, _)| host)
        .unwrap_or(host_port);
    if hostname.is_empty() {
        return None;
    }
    let (user, repo) = split_repo_path(path)?;

    Some(GitURI {
        hostname: hostname.to_string(),
        user: user.to_string(),
        repo: repo.to_string(),
        protocol: GitProtocol::Ssh,
        uri: url.to_string(),
    })
}

fn parse_http_git_url(url: &str) -> Option<GitURI> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (authority, path) = rest.split_once('/')?;
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let hostname = host_port
        .split_once(':')
        .map(|(host, _)| host)
        .unwrap_or(host_port);
    if hostname.is_empty() {
        return None;
    }
    let (user, repo) = split_repo_path(path)?;

    Some(GitURI {
        hostname: hostname.to_string(),
        user: user.to_string(),
        repo: repo.to_string(),
        protocol: GitProtocol::Https,
        uri: url.to_string(),
    })
}

fn split_repo_path(path: &str) -> Option<(&str, &str)> {
    let path = path.trim_end_matches('/');
    let (user, repo) = path.split_once('/')?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if user.is_empty() || repo.is_empty() || repo.contains('/') {
        return None;
    }
    Some((user, repo))
}

pub(crate) fn try_get_repo_from_dir(dir: &PathBuf) -> Result<Option<String>, PjiError> {
    let command = format!("git -C {} config --get remote.origin.url", dir.display());
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .arg("config")
        .arg("--get")
        .arg("remote.origin.url")
        .output()?;

    if output.status.success() {
        let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if url.is_empty() {
            return Err(PjiError::EmptyGitOutput { command });
        }
        return Ok(Some(url));
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        return Ok(None);
    }

    Err(PjiError::GitCommand { command, stderr })
}

pub(crate) fn list_dir(dir: &PathBuf) -> io::Result<Vec<PathBuf>> {
    let mut dirs = vec![];
    for entry in read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    Ok(dirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssh_and_https_with_or_without_git_suffix() {
        for url in [
            "git@github.com:zhanba/pji.git",
            "git@github.com:zhanba/pji",
            "ssh://git@github.com/zhanba/pji.git",
            "ssh://git@github.com:22/zhanba/pji",
            "https://github.com/zhanba/pji.git",
            "https://github.com/zhanba/pji",
            "https://github.com/zhanba/pji/",
        ] {
            let parsed = parse_git_url(url).unwrap_or_else(|| panic!("failed to parse {url}"));
            assert_eq!(parsed.hostname, "github.com");
            assert_eq!(parsed.user, "zhanba");
            assert_eq!(parsed.repo, "pji");
        }
    }

    #[test]
    fn rejects_invalid_or_deep_urls() {
        assert!(parse_git_url("https://github.com/zhanba/pji/issues").is_none());
        assert!(parse_git_url("https:///zhanba/pji.git").is_none());
        assert!(parse_git_url("git@:zhanba/pji.git").is_none());
        assert!(parse_git_url("not-a-url").is_none());
    }
}
